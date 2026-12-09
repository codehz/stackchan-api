//! Head motion: two Feetech SCS0009 servos on the SCSCL bus.
//!
//! Yaw (ID 1) and pitch (ID 2) share UART1 at 1 Mbaud (TX = GPIO6,
//! RX = GPIO7). Yaw can switch to open-loop PWM ("drive") by clearing the
//! EEPROM angle limits; `stop` leaves it there at PWM 0 so the position
//! loop cannot chase a stale goal. Pitch never leaves position mode and
//! slews to the absolute target of a drive, clamped to 5°–85°.
//!
//! Units: degrees at the API edge, raw steps (0..=1000) on the wire.
//! `raw = zero + degrees * 3.2` with the official zero points yaw 460,
//! pitch 620.
//!
//! Yaw signs follow M5Stack's StackChan convention: positive is the servo's
//! increasing-position direction, documented as "turn left" (counter-clockwise
//! seen from above); negative is "turn right" (clockwise). `drive` uses the same
//! sign for PWM: positive CCW, negative CW.

mod scs;

use embassy_time::{Duration, Instant, Timer};
use esp_hal::Async;
use esp_hal::uart::Uart;
use esp_println::println;

use crate::exclusive::Exclusive;
use crate::{bsp, hud};

use scs::Bus;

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
pub(crate) const RAW_MAX: u16 = 1000;

/// SCSCL PWM mode takes the direction in bit 10 of `GOAL_TIME`; bit 15 is the
/// sign bit of `GOAL_SPEED` in closed-loop wheel mode and is ignored here.
/// M5's StackChan BSP (`SCSCL::WritePWM`) encodes the reverse flag the same way.
const PWM_DIRECTION_BIT: u16 = 1 << 10;
const MOVE_TIME_MS: u16 = 0;
/// Position-mode speed for the absolute pitch target of a drive command.
/// Kept low (1000 = top speed, 0 also means max) so a stick flick slews the
/// head up/down smoothly instead of slamming to the angle.
const DRIVE_PITCH_SPEED: u16 = 200;
/// A held velocity drive stops if no client refreshes it; a dropped viewer
/// must not leave the head turning until someone sends `stop`.
const DRIVE_TIMEOUT_MS: u64 = 10_000;
/// Servo command admission: one token every 40 ms, at most two saved. The
/// relay already spaces `drive` at 50 ms; the burst absorbs network jitter.
/// `stop` is never limited.
const ADMIT_INTERVAL_MS: u64 = 40;
const ADMIT_BURST: u8 = 2;
/// Budget for the SCS0009 boot after VM EN is asserted: measured ~680 ms past
/// the PY32 latch before the first position read answers.
const SERVO_BOOT_TIMEOUT: Duration = Duration::from_millis(2000);

#[derive(Debug)]
pub enum MotionError {
    NotReady,
    Uart,
    Timeout,
    Malformed([u8; 4], u8),
    Checksum,
    /// The servo rail could not be restored after a bus fault.
    Power,
    /// Too soon after the last admitted command; nothing was sent to the bus.
    RateLimited,
}

#[derive(Clone, Copy)]
pub struct Pose {
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub spinning: bool,
}

pub struct Motion {
    bus: Bus,
    pose: Pose,
    /// Yaw is in open-loop PWM, not position mode. Stays true after a
    /// drive-stop (PWM 0) until `look`/`home` restore limits.
    yaw_pwm: bool,
    /// Non-zero PWM duty currently applied in wheel mode.
    yaw_driving: bool,
    /// Last pitch angle written to the position loop; `None` forces a rewrite
    /// after a power cycle wiped the servo state.
    pitch_target: Option<f32>,
    /// Deadline for a held yaw drive; `None` when yaw is at rest.
    drive_deadline: Option<Instant>,
    /// Shared token bucket for discrete servo commands.
    admit: Admit,
}

/// Token bucket for `look`/`drive`/`home`. Rejected commands never touch the
/// bus, so a flood costs one clock read and one UDP reply.
struct Admit {
    tokens: u8,
    last: Instant,
}

impl Admit {
    fn new() -> Self {
        Self {
            tokens: ADMIT_BURST,
            last: Instant::now(),
        }
    }

    /// Consume one token if the refill interval has elapsed. `now` is the
    /// caller's `Instant::now()`, taken under the motion lock.
    fn take(&mut self, now: Instant) -> bool {
        if self.tokens < ADMIT_BURST {
            let elapsed_ms = now.saturating_duration_since(self.last).as_millis();
            let steps = elapsed_ms / ADMIT_INTERVAL_MS;
            if steps > 0 {
                let add = steps.min(u64::from(ADMIT_BURST - self.tokens)) as u8;
                self.tokens += add;
                self.last += Duration::from_millis(u64::from(add) * ADMIT_INTERVAL_MS);
                if self.tokens == ADMIT_BURST {
                    self.last = now;
                }
            }
        } else {
            self.last = now;
        }
        if self.tokens == 0 {
            return false;
        }
        self.tokens -= 1;
        true
    }
}

static STORE: Exclusive<Motion> = Exclusive::new();

pub async fn init(uart: Uart<'static, Async>) {
    let mut motion = Motion::new(uart);
    motion.bringup().await;
    STORE.set(motion).await;
}

async fn with_motion<R>(
    operation: impl AsyncFnOnce(&mut Motion) -> Result<R, MotionError>,
) -> Result<R, MotionError> {
    let mut guard = STORE.lock().await;
    operation(guard.get().ok_or(MotionError::NotReady)?).await
}

pub async fn look(yaw_deg: f32, pitch_deg: f32, speed: u16) -> Result<Pose, MotionError> {
    with_motion(async |motion| motion.look(yaw_deg, pitch_deg, speed).await).await
}

/// Continuous yaw velocity plus an absolute pitch target.
pub async fn drive(yaw_vel: i16, pitch_deg: f32) -> Result<(), MotionError> {
    with_motion(async |motion| motion.drive(yaw_vel, pitch_deg).await).await
}

pub async fn stop() -> Result<Pose, MotionError> {
    with_motion(async |motion| motion.stop().await).await
}

pub async fn home() -> Result<Pose, MotionError> {
    look(0.0, 45.0, 500).await
}

pub async fn refresh_pose() -> Result<Pose, MotionError> {
    with_motion(async |motion| motion.read_pose().await).await
}

/// Serial diagnostic: times one bare read of each servo, with no power
/// recovery behind it, so a dead bus stays visible.
pub async fn probe_read() -> Result<(), MotionError> {
    with_motion(async |motion| {
        let started = Instant::now();
        for id in [YAW_SERVO_ID, PITCH_SERVO_ID] {
            match motion.bus.read_u16(id, scs::ADDR_PRESENT_POSITION).await {
                Ok(raw) => println!(
                    "motion: probe read id={id} raw={raw} at {} ms",
                    started.elapsed().as_millis()
                ),
                Err(error) => println!(
                    "motion: probe read id={id} failed {error:?} at {} ms",
                    started.elapsed().as_millis()
                ),
            }
        }
        Ok(())
    })
    .await
}

/// Serial diagnostic: drops VM EN like deep idle does, re-asserts it, and
/// logs each read until the servos answer. Leaves them configured and holding.
pub async fn probe_power_cycle(down_ms: u64) -> Result<(), MotionError> {
    with_motion(async |motion| motion.probe_power_cycle(down_ms).await).await
}

/// Waits out the SCS0009 boot after VM EN, then re-applies the RAM-only servo
/// state and holds the measured pose. Deep idle drops the rail, so torque and
/// limits have to be reprogrammed before a restored pose can move anything.
pub async fn restore_after_power_cycle() -> Result<(), MotionError> {
    with_motion(async |motion| {
        motion.await_ready(SERVO_BOOT_TIMEOUT).await?;
        motion.reseat_after_cycle().await
    })
    .await
}

/// Stops a drive that no client has refreshed, so a crashed viewer cannot keep
/// the head turning into its cable or a mechanical stop.
#[embassy_executor::task]
pub async fn drive_watchdog_task() -> ! {
    loop {
        Timer::after(Duration::from_millis(500)).await;
        let mut guard = STORE.lock().await;
        let Some(motion) = guard.get() else {
            continue;
        };
        let expired = motion.driving()
            && motion
                .drive_deadline
                .is_some_and(|deadline| Instant::now() >= deadline);
        if expired {
            println!("motion: drive watchdog stopped the head");
            if let Err(error) = motion.stop().await {
                println!("motion: watchdog stop failed: {error:?}");
            }
        }
    }
}

impl Motion {
    /// Admit one discrete servo command. `stop` bypasses this and can always
    /// halt the head.
    fn admit(&mut self) -> Result<(), MotionError> {
        if self.admit.take(Instant::now()) {
            Ok(())
        } else {
            Err(MotionError::RateLimited)
        }
    }

    fn new(uart: Uart<'static, Async>) -> Self {
        Self {
            bus: Bus::new(uart),
            pose: Pose {
                yaw_deg: 0.0,
                pitch_deg: 45.0,
                spinning: false,
            },
            yaw_pwm: false,
            yaw_driving: false,
            pitch_target: None,
            drive_deadline: None,
            admit: Admit::new(),
        }
    }

    async fn bringup(&mut self) {
        // Restore position limits: a previous session may have left the yaw
        // servo in PWM mode (angle limits zeroed in EEPROM). Configure every
        // servo to answer reads only, so writes never leave status packets
        // behind on the shared bus.
        for id in [YAW_SERVO_ID, PITCH_SERVO_ID] {
            if let Err(error) = self.bus.configure_servo(id).await {
                println!("motion: servo {id} configure failed: {error:?}");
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
                    .bus
                    .write_position(
                        YAW_SERVO_ID,
                        angle_to_raw(pose.yaw_deg, YAW_ZERO_RAW),
                        MOVE_TIME_MS,
                        0,
                    )
                    .await;
                let pitch = pose.pitch_deg.clamp(PITCH_MIN_DEG, PITCH_MAX_DEG);
                let _ = self
                    .bus
                    .write_position(
                        PITCH_SERVO_ID,
                        angle_to_raw(pitch, PITCH_ZERO_RAW),
                        MOVE_TIME_MS,
                        0,
                    )
                    .await;
                self.pitch_target = Some(pitch);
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
        self.admit()?;
        let yaw = clamp_yaw(yaw_deg);
        let pitch = clamp_pitch(pitch_deg);
        let speed = speed.min(1000);

        for attempt in 0..3 {
            if self.yaw_pwm {
                self.bus.set_position_mode(YAW_SERVO_ID).await?;
                self.yaw_pwm = false;
            }
            self.yaw_driving = false;
            self.write_look(yaw, pitch, speed).await?;
            self.pitch_target = Some(pitch);
            match self.verify_bus().await {
                Ok(false) => break,
                // The read re-enabled the servo rail, so the moves above were
                // applied to powered-off servos and must be repeated.
                Ok(true) if attempt < 2 => continue,
                Ok(true) => return Err(MotionError::Power),
                Err(error) => return Err(error),
            }
        }

        self.drive_deadline = None;
        self.pose.yaw_deg = yaw;
        self.pose.pitch_deg = pitch;
        self.sync_driving();
        Ok(self.snapshot())
    }

    async fn write_look(&mut self, yaw: f32, pitch: f32, speed: u16) -> Result<(), MotionError> {
        self.bus
            .write_position(
                YAW_SERVO_ID,
                angle_to_raw(yaw, YAW_ZERO_RAW),
                MOVE_TIME_MS,
                speed,
            )
            .await?;
        self.bus
            .write_position(
                PITCH_SERVO_ID,
                angle_to_raw(pitch, PITCH_ZERO_RAW),
                MOVE_TIME_MS,
                speed,
            )
            .await
    }

    /// Continuous drive: yaw velocity `-1000..=1000` on open-loop PWM and an
    /// absolute pitch target clamped to 5°–85°. Zero yaw coasts the wheel and
    /// leaves pitch at its target; the pitch loop is only rewritten when the
    /// target changes.
    pub async fn drive(&mut self, yaw_vel: i16, pitch_deg: f32) -> Result<(), MotionError> {
        self.admit()?;
        let yaw_vel = yaw_vel.clamp(-1000, 1000);
        let pitch = clamp_pitch(pitch_deg);

        for attempt in 0..3 {
            self.apply_yaw_vel(yaw_vel).await?;
            self.apply_pitch_target(pitch).await?;
            match self.verify_bus().await {
                Ok(false) => {
                    if yaw_vel == 0 {
                        self.drive_deadline = None;
                        self.sync_driving();
                    } else {
                        self.arm_drive();
                    }
                    return Ok(());
                }
                Ok(true) if attempt < 2 => continue,
                Ok(true) => return Err(MotionError::Power),
                Err(error) => return Err(error),
            }
        }
        Err(MotionError::Power)
    }

    async fn apply_yaw_vel(&mut self, yaw_vel: i16) -> Result<(), MotionError> {
        if yaw_vel == 0 {
            if self.yaw_driving {
                self.stop_yaw_drive().await?;
            }
            return Ok(());
        }
        let encoded = encode_pwm(yaw_vel);
        if !self.yaw_pwm {
            // Mark the mode before the EEPROM switch. If this future is
            // cancelled half-way, `look` still restores position mode
            // instead of writing a position into wheel mode.
            self.yaw_pwm = true;
            if let Err(error) = self.bus.set_pwm_mode(YAW_SERVO_ID).await {
                self.yaw_pwm = false;
                return Err(error);
            }
        }
        self.bus
            .write_u16(YAW_SERVO_ID, scs::ADDR_GOAL_TIME, encoded)
            .await?;
        self.yaw_driving = true;
        Ok(())
    }

    async fn apply_pitch_target(&mut self, pitch: f32) -> Result<(), MotionError> {
        if self.pitch_target == Some(pitch) {
            return Ok(());
        }
        self.bus
            .write_position(
                PITCH_SERVO_ID,
                angle_to_raw(pitch, PITCH_ZERO_RAW),
                MOVE_TIME_MS,
                DRIVE_PITCH_SPEED,
            )
            .await?;
        self.pitch_target = Some(pitch);
        Ok(())
    }

    pub async fn stop(&mut self) -> Result<Pose, MotionError> {
        if self.yaw_driving {
            self.stop_yaw_drive().await?;
        }
        // Halt any pitch slew at the present angle; this also proves the bus
        // answers when nothing was driving.
        self.stop_pitch().await?;
        self.drive_deadline = None;
        self.sync_driving();
        Ok(self.snapshot())
    }

    /// Kill yaw PWM without restoring angle limits.
    ///
    /// Re-entering position mode here is what looks like a reverse twitch:
    /// present position is sampled while still moving (or GOAL_POSITION still
    /// holds the last `look` target), then time=0/speed=0 means "max speed"
    /// toward that stale goal. Continuous drive should coast; `look`/`home`
    /// are the ones that switch back to the position loop.
    async fn stop_yaw_drive(&mut self) -> Result<(), MotionError> {
        self.bus
            .write_u16(YAW_SERVO_ID, scs::ADDR_GOAL_TIME, 0)
            .await?;
        self.yaw_driving = false;
        let raw = self
            .read_u16_checked(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
            .await?;
        self.pose.yaw_deg = raw_to_angle(raw, YAW_ZERO_RAW);
        Ok(())
    }

    async fn stop_pitch(&mut self) -> Result<(), MotionError> {
        let current = self
            .read_u16_checked(PITCH_SERVO_ID, scs::ADDR_PRESENT_POSITION)
            .await
            .map(|raw| raw_to_angle(raw, PITCH_ZERO_RAW))?;
        let current = clamp_pitch(current);
        self.bus
            .write_position(
                PITCH_SERVO_ID,
                angle_to_raw(current, PITCH_ZERO_RAW),
                MOVE_TIME_MS,
                0,
            )
            .await?;
        self.pose.pitch_deg = current;
        self.pitch_target = Some(current);
        Ok(())
    }

    fn driving(&self) -> bool {
        self.yaw_driving
    }

    fn arm_drive(&mut self) {
        self.drive_deadline = Some(Instant::now() + Duration::from_millis(DRIVE_TIMEOUT_MS));
        self.sync_driving();
    }

    fn sync_driving(&mut self) {
        self.pose.spinning = self.driving();
        hud::set_pose(self.pose.yaw_deg, self.pose.pitch_deg, self.pose.spinning);
    }

    /// Live pose with a single bus-fault recovery attempt.
    pub async fn read_pose(&mut self) -> Result<Pose, MotionError> {
        let yaw_raw = self
            .read_u16_checked(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
            .await?;
        let pitch_raw = self
            .read_u16_checked(PITCH_SERVO_ID, scs::ADDR_PRESENT_POSITION)
            .await?;
        self.store_pose(yaw_raw, pitch_raw);
        Ok(self.snapshot())
    }

    /// Bring-up read: does not re-enter power recovery while the bus itself is
    /// being initialized.
    async fn read_pose_raw(&mut self) -> Result<Pose, MotionError> {
        let yaw_raw = self
            .bus
            .read_u16(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
            .await?;
        let pitch_raw = self
            .bus
            .read_u16(PITCH_SERVO_ID, scs::ADDR_PRESENT_POSITION)
            .await?;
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
        match self.bus.read_u16(id, address).await {
            Ok(value) => Ok(value),
            Err(MotionError::Uart | MotionError::Timeout) => {
                self.recover_bus().await?;
                self.bus.read_u16(id, address).await
            }
            Err(error) => Err(error),
        }
    }

    /// Confirms the bus answers. Returns `true` when the read had to power
    /// the servos back on, meaning the caller's previous write was lost.
    async fn verify_bus(&mut self) -> Result<bool, MotionError> {
        match self
            .bus
            .read_u16(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
            .await
        {
            Ok(_) => Ok(false),
            Err(MotionError::Uart | MotionError::Timeout) => {
                let cycled = self.recover_bus().await?;
                self.bus
                    .read_u16(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
                    .await?;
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
        self.await_ready(SERVO_BOOT_TIMEOUT)
            .await
            .map_err(|error| {
                println!("motion: servos did not answer after power restore");
                error
            })?;

        self.reseat_after_cycle().await?;
        Ok(true)
    }

    /// Polls the yaw servo until it answers. The PY32 latch only proves the
    /// rail is on; the SCS0009 answer ~0.7 s later (measured), so a fixed
    /// settle delay is a guess and a single 20 ms read is too eager.
    async fn await_ready(&mut self, timeout: Duration) -> Result<(), MotionError> {
        let started = Instant::now();
        let mut logged = false;
        loop {
            match self
                .bus
                .read_u16(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
                .await
            {
                Ok(_) => {
                    if logged {
                        println!(
                            "motion: servos answered after {} ms",
                            started.elapsed().as_millis()
                        );
                    }
                    return Ok(());
                }
                Err(error) => {
                    if !logged {
                        println!("motion: waiting for servo boot ({error:?})");
                        logged = true;
                    }
                }
            }
            if started.elapsed() >= timeout {
                return Err(MotionError::Power);
            }
            Timer::after(Duration::from_millis(20)).await;
        }
    }

    /// Re-programs both servos after a power cycle and holds the measured
    /// position; a stale commanded angle must not snap the head to it.
    async fn reseat_after_cycle(&mut self) -> Result<(), MotionError> {
        // The servos power-cycled, so mode, torque and goals are gone.
        self.yaw_pwm = false;
        self.yaw_driving = false;
        self.pitch_target = None;
        self.drive_deadline = None;
        self.pose.spinning = false;
        for id in [YAW_SERVO_ID, PITCH_SERVO_ID] {
            self.bus.configure_servo(id).await?;
        }

        let yaw_raw = self
            .bus
            .read_u16(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
            .await
            .ok();
        let pitch_raw = self
            .bus
            .read_u16(PITCH_SERVO_ID, scs::ADDR_PRESENT_POSITION)
            .await
            .ok();
        if let (Some(yaw_raw), Some(pitch_raw)) = (yaw_raw, pitch_raw) {
            self.pose.yaw_deg = raw_to_angle(yaw_raw, YAW_ZERO_RAW);
            self.pose.pitch_deg = raw_to_angle(pitch_raw, PITCH_ZERO_RAW);
            let _ = self
                .bus
                .write_position(YAW_SERVO_ID, yaw_raw, MOVE_TIME_MS, 0)
                .await;
            let _ = self
                .bus
                .write_position(PITCH_SERVO_ID, pitch_raw, MOVE_TIME_MS, 0)
                .await;
            self.pitch_target = Some(clamp_pitch(self.pose.pitch_deg));
            hud::set_pose(self.pose.yaw_deg, self.pose.pitch_deg, false);
            println!(
                "motion: servo power restored yaw={:.1} pitch={:.1}",
                self.pose.yaw_deg, self.pose.pitch_deg
            );
        } else {
            println!("motion: servo power restored, position read failed");
        }
        Ok(())
    }

    /// Deep-idle power cycle with per-read logging. The down time and every
    /// failed response window show whether the budget after VM EN is the
    /// problem or the bus needs longer than one 20 ms read.
    async fn probe_power_cycle(&mut self, down_ms: u64) -> Result<(), MotionError> {
        // Disarm a drive first: wheel mode does not survive the rail going away.
        let _ = self
            .bus
            .write_u16(YAW_SERVO_ID, scs::ADDR_GOAL_TIME, 0)
            .await;
        self.yaw_pwm = false;
        self.yaw_driving = false;
        self.pitch_target = None;
        self.pose.spinning = false;
        self.drive_deadline = None;

        let off = Instant::now();
        bsp::i2c::disable_servo_power().await.map_err(|error| {
            println!("motion: probe rail off failed: {error:?}");
            MotionError::Power
        })?;
        println!(
            "motion: probe rail off after {} ms, down {down_ms} ms",
            off.elapsed().as_millis()
        );
        Timer::after(Duration::from_millis(down_ms)).await;

        let up = Instant::now();
        let cycled = bsp::i2c::ensure_servo_power().await.map_err(|error| {
            println!("motion: probe rail on failed: {error:?}");
            MotionError::Power
        })?;
        println!(
            "motion: probe rail on latched={cycled} after {} ms",
            up.elapsed().as_millis()
        );

        let deadline = up.elapsed() + Duration::from_secs(5);
        let mut reads = 0u32;
        loop {
            reads += 1;
            match self
                .bus
                .read_u16(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
                .await
            {
                Ok(raw) => {
                    println!(
                        "motion: probe yaw answered raw={raw} after {} ms ({reads} reads)",
                        up.elapsed().as_millis()
                    );
                    break;
                }
                Err(error) => println!(
                    "motion: probe yaw read {reads} failed {error:?} at {} ms",
                    up.elapsed().as_millis()
                ),
            }
            if up.elapsed() >= deadline {
                println!(
                    "motion: probe gave up after {} ms",
                    up.elapsed().as_millis()
                );
                return Err(MotionError::Power);
            }
            Timer::after(Duration::from_millis(20)).await;
        }

        self.reseat_after_cycle().await?;
        Ok(())
    }

    fn snapshot(&self) -> Pose {
        self.pose
    }
}

fn clamp_yaw(degrees: f32) -> f32 {
    degrees.clamp(YAW_MIN_DEG, YAW_MAX_DEG)
}

fn clamp_pitch(degrees: f32) -> f32 {
    degrees.clamp(PITCH_MIN_DEG, PITCH_MAX_DEG)
}

fn encode_pwm(velocity: i16) -> u16 {
    if velocity < 0 {
        velocity.unsigned_abs() | PWM_DIRECTION_BIT
    } else {
        velocity as u16
    }
}

fn angle_to_raw(degrees: f32, zero: f32) -> u16 {
    let raw = zero + degrees * RAW_PER_DEGREE;
    (raw + 0.5).clamp(RAW_MIN as f32, RAW_MAX as f32) as u16
}

fn raw_to_angle(raw: u16, zero: f32) -> f32 {
    (raw as f32 - zero) / RAW_PER_DEGREE
}
