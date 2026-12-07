//! Head motion: two Feetech SCS0009 servos on the SCSCL bus.
//!
//! Yaw (ID 1) and pitch (ID 2) share UART1 at 1 Mbaud (TX = GPIO6,
//! RX = GPIO7). Yaw can switch to open-loop PWM ("spin") by clearing the
//! EEPROM angle limits; pitch never leaves position mode.
//!
//! Units: degrees at the API edge, raw steps (0..=1000) on the wire.
//! `raw = zero + degrees * 3.2` with the official zero points yaw 460,
//! pitch 620.

use core::cell::UnsafeCell;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::{Read, Write};
use esp_hal::Async;
use esp_hal::uart::Uart;
use esp_println::println;

use crate::{bsp, hud};

pub const YAW_SERVO_ID: u8 = 1;
pub const PITCH_SERVO_ID: u8 = 2;

pub const YAW_MIN_DEG: f32 = -128.0;
pub const YAW_MAX_DEG: f32 = 128.0;
pub const PITCH_MIN_DEG: f32 = 5.0;
pub const PITCH_MAX_DEG: f32 = 85.0;

const YAW_ZERO_RAW: f32 = 460.0;
const PITCH_ZERO_RAW: f32 = 620.0;
const RAW_PER_DEGREE: f32 = 3.2;
const RAW_MIN: u16 = 0;
const RAW_MAX: u16 = 1000;

const ADDR_MIN_ANGLE_LIMIT: u8 = 9;
const ADDR_TORQUE_ENABLE: u8 = 40;
const ADDR_GOAL_POSITION: u8 = 42;
const ADDR_GOAL_TIME: u8 = 44;
const ADDR_LOCK: u8 = 48;
const ADDR_RESPONSE_LEVEL: u8 = 8;
const ADDR_PRESENT_POSITION: u8 = 56;

const INSTR_READ: u8 = 0x02;
const INSTR_WRITE: u8 = 0x03;

const PWM_DIRECTION_BIT: u16 = 1 << 15;
const RESPONSE_TIMEOUT_MS: u64 = 20;
const DRAIN_AFTER_WRITE_MS: u64 = 6;
const DRAIN_AFTER_EEPROM_MS: u64 = 30;
const MOVE_TIME_MS: u16 = 0;
/// A held spin stops if no client refreshes it; a dropped viewer must not
/// leave the head turning until someone sends `stop`.
const SPIN_TIMEOUT_MS: u64 = 10_000;

#[derive(Debug)]
pub enum MotionError {
    NotReady,
    Uart,
    Timeout,
    Malformed([u8; 4], u8),
    Checksum,
    /// The servo rail could not be restored after a bus fault.
    Power,
}

pub struct Pose {
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub spinning: bool,
}

pub struct Motion {
    uart: Uart<'static, Async>,
    pose: Pose,
    /// Deadline for a held spin; `None` when the yaw axis is not spinning.
    spin_deadline: Option<Instant>,
}

/// The UART driver is deliberately not `Send` (it carries interrupt handler
/// state), but this firmware runs all motion commands on the single
/// thread-mode executor. Access to the cell is serialized by [`BUSY`], so no
/// two tasks ever touch the driver at once.
struct Store(UnsafeCell<Option<Motion>>);

// SAFETY: every access happens while `BUSY` is held by the calling task.
unsafe impl Sync for Store {}

static STORE: Store = Store(UnsafeCell::new(None));
static BUSY: Mutex<CriticalSectionRawMutex, ()> = Mutex::new(());

pub async fn init(uart: Uart<'static, Async>) {
    let mut motion = Motion::new(uart);
    motion.bringup().await;
    let _busy = BUSY.lock().await;
    // SAFETY: protected by `BUSY`.
    unsafe {
        *STORE.0.get() = Some(motion);
    }
}

// SAFETY: callers hold `BUSY` for the entire await, so the borrow cannot
// overlap another motion command.
async fn motion() -> Result<&'static mut Motion, MotionError> {
    unsafe { (&mut *STORE.0.get()).as_mut() }.ok_or(MotionError::NotReady)
}

pub async fn look(yaw_deg: f32, pitch_deg: f32, speed: u16) -> Result<Pose, MotionError> {
    let _busy = BUSY.lock().await;
    motion().await?.look(yaw_deg, pitch_deg, speed).await
}

pub async fn spin(yaw_vel: i16) -> Result<(), MotionError> {
    let _busy = BUSY.lock().await;
    motion().await?.spin(yaw_vel).await
}

pub async fn stop() -> Result<Pose, MotionError> {
    let _busy = BUSY.lock().await;
    motion().await?.stop().await
}

pub async fn home() -> Result<Pose, MotionError> {
    look(0.0, 45.0, 500).await
}

pub async fn refresh_pose() -> Result<Pose, MotionError> {
    let _busy = BUSY.lock().await;
    motion().await?.read_pose().await
}

/// Stops a spin that no client has refreshed, so a crashed viewer cannot keep
/// the yaw axis turning into its cable or a mechanical stop.
#[embassy_executor::task]
pub async fn spin_watchdog_task() -> ! {
    loop {
        Timer::after(Duration::from_millis(500)).await;
        let _busy = BUSY.lock().await;
        let Ok(motion) = motion().await else {
            continue;
        };
        let expired = motion.pose.spinning
            && motion
                .spin_deadline
                .is_some_and(|deadline| Instant::now() >= deadline);
        if expired {
            println!("motion: spin watchdog stopped the head");
            if let Err(error) = motion.stop().await {
                println!("motion: watchdog stop failed: {error:?}");
            }
        }
    }
}

impl Motion {
    fn new(uart: Uart<'static, Async>) -> Self {
        Self {
            uart,
            pose: Pose {
                yaw_deg: 0.0,
                pitch_deg: 45.0,
                spinning: false,
            },
            spin_deadline: None,
        }
    }

    async fn bringup(&mut self) {
        // Restore position limits: a previous session may have left the yaw
        // servo in PWM mode (angle limits zeroed in EEPROM). Configure every
        // servo to answer reads only, so writes never leave status packets
        // behind on the shared bus.
        for id in [YAW_SERVO_ID, PITCH_SERVO_ID] {
            if let Err(error) = self.set_response_level(id, 1).await {
                println!("motion: servo {id} response level failed: {error:?}");
            }
            if let Err(error) = self.set_position_mode(id).await {
                println!("motion: servo {id} position mode failed: {error:?}");
            }
            if let Err(error) = self.write_byte(id, ADDR_TORQUE_ENABLE, 1).await {
                println!("motion: servo {id} torque enable failed: {error:?}");
            }
        }

        match self.read_pose_raw().await {
            Ok(pose) => {
                println!(
                    "motion: servos ready yaw={:.1} pitch={:.1}",
                    pose.yaw_deg, pose.pitch_deg
                );
                hud::set_pose(pose.yaw_deg, pose.pitch_deg, false);
                let _ = self
                    .write_position(
                        YAW_SERVO_ID,
                        angle_to_raw(pose.yaw_deg, YAW_ZERO_RAW),
                        MOVE_TIME_MS,
                        0,
                    )
                    .await;
                let _ = self
                    .write_position(
                        PITCH_SERVO_ID,
                        angle_to_raw(
                            pose.pitch_deg.clamp(PITCH_MIN_DEG, PITCH_MAX_DEG),
                            PITCH_ZERO_RAW,
                        ),
                        MOVE_TIME_MS,
                        0,
                    )
                    .await;
            }
            Err(error) => println!("motion: servo read failed: {error:?}"),
        }
    }

    pub async fn look(
        &mut self,
        yaw_deg: f32,
        pitch_deg: f32,
        speed: u16,
    ) -> Result<Pose, MotionError> {
        let yaw = clamp_yaw(yaw_deg);
        let pitch = clamp_pitch(pitch_deg);
        let speed = speed.min(1000);

        for attempt in 0..3 {
            if self.pose.spinning {
                self.set_position_mode(YAW_SERVO_ID).await?;
                self.pose.spinning = false;
            }
            self.write_look(yaw, pitch, speed).await?;
            match self.verify_bus().await {
                Ok(false) => break,
                // The read re-enabled the servo rail, so the moves above were
                // applied to powered-off servos and must be repeated.
                Ok(true) if attempt < 2 => continue,
                Ok(true) => return Err(MotionError::Power),
                Err(error) => return Err(error),
            }
        }

        self.spin_deadline = None;
        self.pose.yaw_deg = yaw;
        self.pose.pitch_deg = pitch;
        hud::set_pose(yaw, pitch, false);
        Ok(self.snapshot())
    }

    async fn write_look(&mut self, yaw: f32, pitch: f32, speed: u16) -> Result<(), MotionError> {
        self.write_position(
            YAW_SERVO_ID,
            angle_to_raw(yaw, YAW_ZERO_RAW),
            MOVE_TIME_MS,
            speed,
        )
        .await?;
        self.write_position(
            PITCH_SERVO_ID,
            angle_to_raw(pitch, PITCH_ZERO_RAW),
            MOVE_TIME_MS,
            speed,
        )
        .await
    }

    /// Open-loop yaw rotation: `yaw_vel` -1000..=1000, 0 stops the yaw axis.
    pub async fn spin(&mut self, yaw_vel: i16) -> Result<(), MotionError> {
        let velocity = yaw_vel.clamp(-1000, 1000);
        if velocity == 0 {
            self.stop_yaw().await?;
            return Ok(());
        }
        let encoded = if velocity < 0 {
            (velocity.unsigned_abs()) | PWM_DIRECTION_BIT
        } else {
            velocity as u16
        };

        for attempt in 0..3 {
            if !self.pose.spinning {
                // Mark the mode before the EEPROM switch. If this future is
                // cancelled half-way, the next look/stop still restores
                // position mode instead of writing into wheel mode.
                self.pose.spinning = true;
                if let Err(error) = self.set_pwm_mode(YAW_SERVO_ID).await {
                    self.pose.spinning = false;
                    return Err(error);
                }
            }
            self.write_u16(YAW_SERVO_ID, ADDR_GOAL_TIME, encoded)
                .await?;
            match self.verify_bus().await {
                Ok(false) => {
                    self.spin_deadline =
                        Some(Instant::now() + Duration::from_millis(SPIN_TIMEOUT_MS));
                    hud::set_pose(self.pose.yaw_deg, self.pose.pitch_deg, true);
                    return Ok(());
                }
                Ok(true) if attempt < 2 => {
                    // The read power-cycled the servos; re-enter PWM mode.
                    self.pose.spinning = false;
                    continue;
                }
                Ok(true) => return Err(MotionError::Power),
                Err(error) => return Err(error),
            }
        }
        Err(MotionError::Power)
    }

    pub async fn stop(&mut self) -> Result<Pose, MotionError> {
        if self.pose.spinning {
            self.stop_yaw().await?;
        } else {
            // Confirm the bus is alive even when there is nothing to stop, so
            // a dead rail is reported instead of a false 200.
            self.verify_bus().await?;
        }
        self.spin_deadline = None;
        Ok(self.snapshot())
    }

    async fn stop_yaw(&mut self) -> Result<(), MotionError> {
        // No silent fallback: if the current position cannot be read, holding
        // a stale angle would be a lie. The checked read re-enables VM EN and
        // retries once.
        let current = self
            .read_u16_checked(YAW_SERVO_ID, ADDR_PRESENT_POSITION)
            .await
            .map(|raw| raw_to_angle(raw, YAW_ZERO_RAW))?;

        self.write_u16(YAW_SERVO_ID, ADDR_GOAL_TIME, 0).await?;
        self.set_position_mode(YAW_SERVO_ID).await?;
        self.write_position(
            YAW_SERVO_ID,
            angle_to_raw(current, YAW_ZERO_RAW),
            MOVE_TIME_MS,
            0,
        )
        .await?;
        self.pose.yaw_deg = current;
        self.pose.spinning = false;
        self.spin_deadline = None;
        hud::set_pose(self.pose.yaw_deg, self.pose.pitch_deg, false);
        Ok(())
    }

    /// Live pose with a single bus-fault recovery attempt.
    pub async fn read_pose(&mut self) -> Result<Pose, MotionError> {
        let yaw_raw = self
            .read_u16_checked(YAW_SERVO_ID, ADDR_PRESENT_POSITION)
            .await?;
        let pitch_raw = self
            .read_u16_checked(PITCH_SERVO_ID, ADDR_PRESENT_POSITION)
            .await?;
        self.store_pose(yaw_raw, pitch_raw);
        Ok(self.snapshot())
    }

    /// Bring-up read: does not re-enter power recovery while the bus itself is
    /// being initialized.
    async fn read_pose_raw(&mut self) -> Result<Pose, MotionError> {
        let yaw_raw = self.read_u16(YAW_SERVO_ID, ADDR_PRESENT_POSITION).await?;
        let pitch_raw = self.read_u16(PITCH_SERVO_ID, ADDR_PRESENT_POSITION).await?;
        self.store_pose(yaw_raw, pitch_raw);
        Ok(self.snapshot())
    }

    fn store_pose(&mut self, yaw_raw: u16, pitch_raw: u16) {
        self.pose.yaw_deg = raw_to_angle(yaw_raw, YAW_ZERO_RAW);
        self.pose.pitch_deg = raw_to_angle(pitch_raw, PITCH_ZERO_RAW);
        hud::set_pose(self.pose.yaw_deg, self.pose.pitch_deg, self.pose.spinning);
    }

    /// Reads a register, re-asserting servo power once if the line is dead.
    async fn read_u16_checked(&mut self, id: u8, address: u8) -> Result<u16, MotionError> {
        match self.read_u16(id, address).await {
            Ok(value) => Ok(value),
            Err(MotionError::Uart | MotionError::Timeout) => {
                self.recover_bus().await?;
                self.read_u16(id, address).await
            }
            Err(error) => Err(error),
        }
    }

    /// Confirms the bus answers. Returns `true` when the read had to power
    /// the servos back on, meaning the caller's previous write was lost.
    async fn verify_bus(&mut self) -> Result<bool, MotionError> {
        match self.read_u16(YAW_SERVO_ID, ADDR_PRESENT_POSITION).await {
            Ok(_) => Ok(false),
            Err(MotionError::Uart | MotionError::Timeout) => {
                let cycled = self.recover_bus().await?;
                self.read_u16(YAW_SERVO_ID, ADDR_PRESENT_POSITION).await?;
                Ok(cycled)
            }
            Err(error) => Err(error),
        }
    }

    /// Re-asserts VM EN when the servo bus stops answering and rebuilds the
    /// servo state if the rail really was off (a PY32 reset drops the latch).
    async fn recover_bus(&mut self) -> Result<bool, MotionError> {
        println!("motion: servo bus fault, checking servo power");
        let cycled = bsp::i2c::ensure_servo_power().await.map_err(|error| {
            println!("motion: servo power recovery failed: {error:?}");
            MotionError::Power
        })?;
        if !cycled {
            return Ok(false);
        }

        // The rail is back but the SCS0009 boot is not done: writes sent before
        // it answers are silently dropped, so poll a read first instead of
        // reprogramming a servo that is still starting up.
        let mut awake = false;
        for _ in 0..10 {
            if self
                .read_u16(YAW_SERVO_ID, ADDR_PRESENT_POSITION)
                .await
                .is_ok()
            {
                awake = true;
                break;
            }
            Timer::after(Duration::from_millis(100)).await;
        }
        if !awake {
            println!("motion: servos did not answer after power restore");
            return Err(MotionError::Power);
        }

        // The servos power-cycled, so mode, torque and goals are gone.
        self.pose.spinning = false;
        self.spin_deadline = None;
        for id in [YAW_SERVO_ID, PITCH_SERVO_ID] {
            self.set_response_level(id, 1).await?;
            self.set_position_mode(id).await?;
            self.write_byte(id, ADDR_TORQUE_ENABLE, 1).await?;
        }

        // Hold wherever the head physically is; a stale commanded angle must
        // not snap it across the desk after recovery.
        let yaw_raw = self
            .read_u16(YAW_SERVO_ID, ADDR_PRESENT_POSITION)
            .await
            .ok();
        let pitch_raw = self
            .read_u16(PITCH_SERVO_ID, ADDR_PRESENT_POSITION)
            .await
            .ok();
        if let (Some(yaw_raw), Some(pitch_raw)) = (yaw_raw, pitch_raw) {
            self.pose.yaw_deg = raw_to_angle(yaw_raw, YAW_ZERO_RAW);
            self.pose.pitch_deg = raw_to_angle(pitch_raw, PITCH_ZERO_RAW);
            let _ = self
                .write_position(YAW_SERVO_ID, yaw_raw, MOVE_TIME_MS, 0)
                .await;
            let _ = self
                .write_position(PITCH_SERVO_ID, pitch_raw, MOVE_TIME_MS, 0)
                .await;
            hud::set_pose(self.pose.yaw_deg, self.pose.pitch_deg, false);
            println!(
                "motion: servo power restored yaw={:.1} pitch={:.1}",
                self.pose.yaw_deg, self.pose.pitch_deg
            );
        } else {
            println!("motion: servo power restored, position read failed");
        }
        Ok(true)
    }

    fn snapshot(&self) -> Pose {
        Pose {
            yaw_deg: self.pose.yaw_deg,
            pitch_deg: self.pose.pitch_deg,
            spinning: self.pose.spinning,
        }
    }

    async fn set_position_mode(&mut self, id: u8) -> Result<(), MotionError> {
        self.write_byte(id, ADDR_LOCK, 0).await?;
        self.write_memory(
            id,
            ADDR_MIN_ANGLE_LIMIT,
            &[0x00, 0x00, (RAW_MAX >> 8) as u8, (RAW_MAX & 0xFF) as u8],
        )
        .await?;
        self.write_byte(id, ADDR_LOCK, 1).await?;
        self.drain(DRAIN_AFTER_EEPROM_MS).await;
        Ok(())
    }

    async fn set_pwm_mode(&mut self, id: u8) -> Result<(), MotionError> {
        self.write_byte(id, ADDR_LOCK, 0).await?;
        self.write_memory(id, ADDR_MIN_ANGLE_LIMIT, &[0, 0, 0, 0])
            .await?;
        self.write_byte(id, ADDR_LOCK, 1).await?;
        self.drain(DRAIN_AFTER_EEPROM_MS).await;
        Ok(())
    }

    async fn write_position(
        &mut self,
        id: u8,
        position: u16,
        time_ms: u16,
        speed: u16,
    ) -> Result<(), MotionError> {
        let mut data = [0u8; 6];
        data[0..2].copy_from_slice(&position.to_be_bytes());
        data[2..4].copy_from_slice(&time_ms.to_be_bytes());
        data[4..6].copy_from_slice(&speed.to_be_bytes());
        self.write_memory(id, ADDR_GOAL_POSITION, &data).await
    }

    async fn write_byte(&mut self, id: u8, address: u8, value: u8) -> Result<(), MotionError> {
        self.write_memory(id, address, &[value]).await
    }

    async fn write_u16(&mut self, id: u8, address: u8, value: u16) -> Result<(), MotionError> {
        self.write_memory(id, address, &value.to_be_bytes()).await
    }

    async fn write_memory(&mut self, id: u8, address: u8, data: &[u8]) -> Result<(), MotionError> {
        let mut packet = [0u8; 20];
        packet[0] = 0xFF;
        packet[1] = 0xFF;
        packet[2] = id;
        packet[3] = (data.len() + 3) as u8;
        packet[4] = INSTR_WRITE;
        packet[5] = address;
        packet[6..6 + data.len()].copy_from_slice(data);
        let checksum_at = 6 + data.len();
        packet[checksum_at] = checksum(&packet[2..checksum_at]);

        self.uart
            .write_all(&packet[..=checksum_at])
            .await
            .map_err(|_| MotionError::Uart)?;
        Write::flush(&mut self.uart)
            .await
            .map_err(|_| MotionError::Uart)?;
        // Servos with response level 2 answer every write; swallow the
        // status packet so it cannot be mistaken for a read response.
        self.drain(DRAIN_AFTER_WRITE_MS).await;
        Ok(())
    }

    async fn read_u16(&mut self, id: u8, address: u8) -> Result<u16, MotionError> {
        // Clear any status packet still in flight from a previous write.
        self.drain(2).await;
        let mut packet = [0xFF, 0xFF, id, 0x04, INSTR_READ, address, 0x02, 0];
        packet[7] = checksum(&packet[2..7]);
        self.uart
            .write_all(&packet)
            .await
            .map_err(|_| MotionError::Uart)?;
        Write::flush(&mut self.uart)
            .await
            .map_err(|_| MotionError::Uart)?;

        let response = with_timeout(
            Duration::from_millis(RESPONSE_TIMEOUT_MS),
            self.read_response(id),
        )
        .await
        .map_err(|_| MotionError::Timeout)??;
        if response.len < 2 {
            return Err(MotionError::Malformed([0; 4], response.len as u8));
        }
        Ok(u16::from_be_bytes([response.data[0], response.data[1]]))
    }

    async fn read_response(&mut self, id: u8) -> Result<Response, MotionError> {
        // Resynchronize on FF FF ID: late write-status packets or a partially
        // drained response must not corrupt the next read.
        let mut header = [0u8; 4];
        let mut matched = 0;
        loop {
            let mut byte = [0u8; 1];
            self.uart
                .read_exact(&mut byte)
                .await
                .map_err(|_| MotionError::Uart)?;
            match matched {
                0 => {
                    if byte[0] == 0xFF {
                        header[0] = 0xFF;
                        matched = 1;
                    }
                }
                1 => {
                    if byte[0] == 0xFF {
                        header[1] = 0xFF;
                        matched = 2;
                    } else {
                        matched = 0;
                    }
                }
                2 => {
                    header[2] = byte[0];
                    matched = if byte[0] == id {
                        3
                    } else if byte[0] == 0xFF {
                        1
                    } else {
                        0
                    };
                }
                _ => {
                    header[3] = byte[0];
                    break;
                }
            }
        }

        let length = header[3] as usize;
        if !(2..=16).contains(&length) {
            return Err(MotionError::Malformed(header, length as u8));
        }
        let mut body = [0u8; 16];
        self.uart
            .read_exact(&mut body[..length])
            .await
            .map_err(|_| MotionError::Uart)?;
        let sum = header[2].wrapping_add(header[3]).wrapping_add(
            body[..length - 1]
                .iter()
                .fold(0u8, |sum, byte| sum.wrapping_add(*byte)),
        );
        if body[length - 1] != !sum {
            return Err(MotionError::Checksum);
        }
        let data_len = length - 2;
        let mut data = [0u8; 14];
        data[..data_len].copy_from_slice(&body[1..length - 1]);
        Ok(Response {
            data,
            len: data_len,
        })
    }

    async fn set_response_level(&mut self, id: u8, level: u8) -> Result<(), MotionError> {
        self.write_byte(id, ADDR_LOCK, 0).await?;
        self.write_byte(id, ADDR_RESPONSE_LEVEL, level).await?;
        self.write_byte(id, ADDR_LOCK, 1).await?;
        // EEPROM writes are slow; swallow any status packets that arrive
        // because the old response level was still active.
        self.drain(DRAIN_AFTER_EEPROM_MS).await;
        Ok(())
    }

    /// Swallows any pending status packets.
    async fn drain(&mut self, timeout_ms: u64) {
        let _ = with_timeout(Duration::from_millis(timeout_ms), async {
            let mut byte = [0u8; 1];
            loop {
                if embedded_io_async::Read::read(&mut self.uart, &mut byte)
                    .await
                    .is_err()
                {
                    return;
                }
            }
        })
        .await;
    }
}

struct Response {
    data: [u8; 14],
    len: usize,
}

fn checksum(bytes: &[u8]) -> u8 {
    !bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte))
}

fn clamp_yaw(degrees: f32) -> f32 {
    degrees.clamp(YAW_MIN_DEG, YAW_MAX_DEG)
}

fn clamp_pitch(degrees: f32) -> f32 {
    degrees.clamp(PITCH_MIN_DEG, PITCH_MAX_DEG)
}

fn angle_to_raw(degrees: f32, zero: f32) -> u16 {
    let raw = zero + degrees * RAW_PER_DEGREE;
    (raw + 0.5).clamp(RAW_MIN as f32, RAW_MAX as f32) as u16
}

fn raw_to_angle(raw: u16, zero: f32) -> f32 {
    (raw as f32 - zero) / RAW_PER_DEGREE
}
