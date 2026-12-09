//! Head motion: two Feetech SCS0009 servos on the SCSCL bus.
//!
//! Yaw (ID 1) and pitch (ID 2) share UART1 at 1 Mbaud (TX = GPIO6,
//! RX = GPIO7). Yaw can switch to open-loop PWM ("drive") by clearing the
//! EEPROM angle limits; `stop` leaves it there at PWM 0 so the position
//! loop cannot chase a stale goal. Pitch never leaves position mode and
//! slews to the absolute target of a drive, clamped to 5°–85°.
//!
//! The SCSCL memory map has no writable acceleration register (address 41 is
//! undefined; the factory acceleration at 83 is read-only), so acceleration
//! and deceleration are shaped here: a 50 Hz task walks acceleration-limited
//! trajectories and streams intermediate servo goals. Commands only retarget
//! the trajectory, keeping its current setpoint and velocity, so a new drive
//! value mid-move bends the ramp instead of snapping the head.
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
/// One-shot writes (hold/stop) let the position loop use its own speed.
const MOVE_TIME_MS: u16 = 0;
/// Interpolation step floor. The task sleeps this long and then measures the
/// real interval, so bus time does not stretch the commanded velocity; that
/// measured interval is also written as the servo goal time.
const TICK_MS: u64 = 20;
/// Acceleration of the position-mode trajectories, raw steps/s².
const POS_ACCEL: f32 = 1600.0;
/// Max pitch speed for a `drive` target, raw steps/s (1000 = full speed).
/// Keeps a stick flick from slamming the head up/down.
const DRIVE_PITCH_SPEED: f32 = 400.0;
/// Yaw PWM slew, PWM units/s: 0 → 1000 in 250 ms.
const YAW_VEL_ACCEL: f32 = 4000.0;
/// Raw steps within this distance count as arrived.
const POSE_DEADBAND: f32 = 0.5;
/// A held velocity drive stops if no client refreshes it; a dropped viewer
/// must not leave the head turning until someone sends `stop`.
const DRIVE_TIMEOUT_MS: u64 = 10_000;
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
}

#[derive(Clone, Copy)]
pub struct Pose {
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub spinning: bool,
}

/// One position-mode axis, tracked in raw servo steps.
///
/// `cmd` is the setpoint last streamed to the servo, not the measured angle;
/// retargeting from it keeps a new command continuous with the ramp already in
/// flight. The raw goal is only written when its rounded value changes, so an
/// idle axis costs no bus time.
struct Axis {
    goal: f32,
    cmd: f32,
    vel: f32,
    vmax: f32,
    active: bool,
    /// `cmd` came from a servo read or a hold write. Until then a command must
    /// read the present position before it can ramp from anything real.
    known: bool,
    written: Option<u16>,
}

impl Axis {
    const fn unknown() -> Self {
        Self {
            goal: 0.0,
            cmd: 0.0,
            vel: 0.0,
            vmax: 1.0,
            active: false,
            known: false,
            written: None,
        }
    }

    /// Adopt a measured position (or a hold goal) with zero velocity.
    fn reset(&mut self, cmd: f32) {
        self.goal = cmd;
        self.cmd = cmd;
        self.vel = 0.0;
        self.active = false;
        self.known = true;
        self.written = None;
    }

    fn forget(&mut self) {
        self.active = false;
        self.vel = 0.0;
        self.known = false;
        self.written = None;
    }

    /// Retarget without touching the setpoint or velocity: an intermediate
    /// command bends the ramp, it never restarts it.
    fn aim(&mut self, goal: f32, vmax: f32) {
        self.goal = goal;
        self.vmax = vmax.max(1.0);
        if (goal - self.cmd).abs() <= POSE_DEADBAND {
            self.cmd = goal;
            self.vel = 0.0;
            self.active = false;
        } else {
            self.active = true;
        }
    }

    /// Advance one tick and return a new raw goal when it changed.
    ///
    /// Constant acceleration with a braking-distance gate: full speed while
    /// far away, then decelerate so the axis lands on the goal instead of
    /// overshooting. A retarget behind the current motion first brakes through
    /// zero and then accelerates the other way, because the velocity error is
    /// clamped by `POS_ACCEL * dt`.
    fn step(&mut self, dt: f32) -> Option<u16> {
        if !self.active {
            return None;
        }
        let err = self.goal - self.cmd;
        let dist = err.abs();
        if dist <= POSE_DEADBAND {
            self.cmd = self.goal;
            self.vel = 0.0;
            self.active = false;
        } else {
            let dir = err.signum();
            let brake = self.vel * self.vel / (2.0 * POS_ACCEL);
            let v_target = if dist <= brake { 0.0 } else { dir * self.vmax };
            let dv = (v_target - self.vel).clamp(-POS_ACCEL * dt, POS_ACCEL * dt);
            self.vel += dv;
            let next = self.cmd + self.vel * dt;
            let next_err = self.goal - next;
            if next_err.signum() != dir || next_err.abs() <= POSE_DEADBAND {
                self.cmd = self.goal;
                self.vel = 0.0;
                self.active = false;
            } else {
                self.cmd = next;
            }
        }
        let raw = self.cmd_raw();
        if self.written == Some(raw) {
            None
        } else {
            Some(raw)
        }
    }

    fn cmd_raw(&self) -> u16 {
        (self.cmd + 0.5).clamp(RAW_MIN as f32, RAW_MAX as f32) as u16
    }
}

pub struct Motion {
    bus: Bus,
    pose: Pose,
    /// Yaw is in open-loop PWM, not position mode. Stays true after a
    /// drive-stop (PWM 0) until `look`/`home` restore limits.
    yaw_pwm: bool,
    /// Target yaw PWM velocity from the last drive (−1000…1000).
    yaw_vel_target: i16,
    /// Present PWM command, slewed toward the target.
    yaw_pwm_cmd: f32,
    /// Last encoded duty written, so a resting wheel costs no bus time.
    yaw_pwm_sent: Option<u16>,
    /// Position-mode trajectory for yaw (`look`/`home`).
    yaw_pos: Axis,
    /// Pitch is always position mode.
    pitch: Axis,
    /// Deadline for a held yaw drive; `None` when yaw is at rest.
    drive_deadline: Option<Instant>,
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

/// Smoothly retarget the yaw wheel velocity and the absolute pitch angle.
pub async fn drive(yaw_vel: i16, pitch_deg: f32) -> Result<Pose, MotionError> {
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

/// Drives the interpolation and the held-drive watchdog.
///
/// The sleep is a floor, not a period: the real interval is measured so bus
/// transactions (each write drains for a few ms) do not slow the commanded
/// velocity. When nothing is moving the tick only takes the lock and returns.
#[embassy_executor::task]
pub async fn motion_task() -> ! {
    let mut last = Instant::now();
    loop {
        Timer::after(Duration::from_millis(TICK_MS)).await;
        let now = Instant::now();
        let dt = now.saturating_duration_since(last).as_micros() as f32 / 1_000_000.0;
        last = now;
        let mut guard = STORE.lock().await;
        let Some(motion) = guard.get() else {
            continue;
        };
        motion.tick(dt.clamp(0.005, 0.100)).await;
    }
}

impl Motion {
    fn new(uart: Uart<'static, Async>) -> Self {
        Self {
            bus: Bus::new(uart),
            pose: Pose {
                yaw_deg: 0.0,
                pitch_deg: 45.0,
                spinning: false,
            },
            yaw_pwm: false,
            yaw_vel_target: 0,
            yaw_pwm_cmd: 0.0,
            yaw_pwm_sent: None,
            yaw_pos: Axis::unknown(),
            pitch: Axis::unknown(),
            drive_deadline: None,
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
                let yaw_raw = angle_to_raw(pose.yaw_deg, YAW_ZERO_RAW);
                let pitch = pose.pitch_deg.clamp(PITCH_MIN_DEG, PITCH_MAX_DEG);
                let pitch_raw = angle_to_raw(pitch, PITCH_ZERO_RAW);
                let _ = self
                    .bus
                    .write_position(YAW_SERVO_ID, yaw_raw, MOVE_TIME_MS, 0)
                    .await;
                let _ = self
                    .bus
                    .write_position(PITCH_SERVO_ID, pitch_raw, MOVE_TIME_MS, 0)
                    .await;
                self.yaw_pos.reset(f32::from(yaw_raw));
                self.yaw_pos.written = Some(yaw_raw);
                self.pitch.reset(f32::from(pitch_raw));
                self.pitch.written = Some(pitch_raw);
                self.pose.pitch_deg = pitch;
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
        let vmax = look_speed_vmax(speed);
        let yaw_raw = angle_to_raw(yaw, YAW_ZERO_RAW);
        let pitch_raw = angle_to_raw(pitch, PITCH_ZERO_RAW);

        for attempt in 0..3 {
            if self.yaw_pwm {
                self.bus.set_position_mode(YAW_SERVO_ID).await?;
                self.yaw_pwm = false;
                self.yaw_pwm_cmd = 0.0;
                self.yaw_pwm_sent = None;
                self.yaw_pos.forget();
            }
            self.yaw_vel_target = 0;
            self.drive_deadline = None;
            if !self.yaw_pos.known {
                // Coming from wheel mode (or a failed bring-up): the measured
                // angle is the only honest starting point, and the hold write
                // stops the position loop from chasing the previous goal.
                let raw = self
                    .read_u16_checked(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
                    .await?;
                self.bus
                    .write_position(YAW_SERVO_ID, raw, MOVE_TIME_MS, 0)
                    .await?;
                self.yaw_pos.reset(f32::from(raw));
                self.yaw_pos.written = Some(raw);
                self.pose.yaw_deg = raw_to_angle(raw, YAW_ZERO_RAW);
            }
            if !self.pitch.known {
                let raw = self
                    .read_u16_checked(PITCH_SERVO_ID, scs::ADDR_PRESENT_POSITION)
                    .await?;
                self.pitch.reset(f32::from(raw));
                self.pitch.written = Some(raw);
                self.pose.pitch_deg = raw_to_angle(raw, PITCH_ZERO_RAW);
            }

            self.yaw_pos.aim(f32::from(yaw_raw), vmax);
            self.pitch.aim(f32::from(pitch_raw), vmax);
            match self.verify_bus().await {
                Ok(false) => break,
                // The read re-enabled the servo rail, so the trajectory state
                // above was applied to powered-off servos and must be redone.
                Ok(true) if attempt < 2 => continue,
                Ok(true) => return Err(MotionError::Power),
                Err(error) => return Err(error),
            }
        }

        self.pose.yaw_deg = yaw;
        self.pose.pitch_deg = pitch;
        self.sync_driving();
        Ok(self.snapshot())
    }

    /// Retarget yaw velocity and the absolute pitch angle. The wheel velocity
    /// is slewed in the tick task, so consecutive drive commands (even at
    /// pointer-event rate) bend the ramp instead of stepping the PWM duty.
    pub async fn drive(&mut self, yaw_vel: i16, pitch_deg: f32) -> Result<Pose, MotionError> {
        let yaw_vel = yaw_vel.clamp(-1000, 1000);
        let pitch = clamp_pitch(pitch_deg);
        let pitch_raw = angle_to_raw(pitch, PITCH_ZERO_RAW);

        for attempt in 0..3 {
            if !self.pitch.known {
                let raw = self
                    .read_u16_checked(PITCH_SERVO_ID, scs::ADDR_PRESENT_POSITION)
                    .await?;
                self.pitch.reset(f32::from(raw));
                self.pitch.written = Some(raw);
            }
            if yaw_vel != 0 {
                // A wheel command supersedes a yaw position trajectory.
                self.yaw_pos.active = false;
                if !self.yaw_pwm {
                    // Mark the mode before the EEPROM switch. If this future
                    // is cancelled half-way, `look` still restores position
                    // mode instead of writing a position into wheel mode.
                    self.yaw_pwm = true;
                    self.yaw_pwm_cmd = 0.0;
                    self.yaw_pwm_sent = None;
                    if let Err(error) = self.bus.set_pwm_mode(YAW_SERVO_ID).await {
                        self.yaw_pwm = false;
                        return Err(error);
                    }
                }
                self.yaw_vel_target = yaw_vel;
                self.drive_deadline =
                    Some(Instant::now() + Duration::from_millis(DRIVE_TIMEOUT_MS));
            } else {
                // Do not switch modes when only the pitch target changed.
                self.yaw_vel_target = 0;
                self.drive_deadline = None;
            }
            self.pitch.aim(f32::from(pitch_raw), DRIVE_PITCH_SPEED);

            match self.verify_bus().await {
                Ok(false) => break,
                Ok(true) if attempt < 2 => continue,
                Ok(true) => return Err(MotionError::Power),
                Err(error) => return Err(error),
            }
        }

        self.pose.pitch_deg = pitch;
        self.sync_driving();
        Ok(self.snapshot())
    }

    /// One interpolation step: stream changed position goals, slew the yaw
    /// wheel toward its target, then service the held-drive watchdog.
    async fn tick(&mut self, dt: f32) {
        if self
            .drive_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            println!("motion: drive watchdog stopped the head");
            if let Err(error) = self.stop().await {
                println!("motion: watchdog stop failed: {error:?}");
            }
            return;
        }

        let yaw_position = !self.yaw_pwm && self.yaw_pos.active;
        let wheel =
            self.yaw_pwm && (self.yaw_vel_target != 0 || self.yaw_pwm_cmd.abs() >= POSE_DEADBAND);
        if !yaw_position && !self.pitch.active && !wheel {
            return;
        }

        let mut failed = false;
        // Intermediate goals carry speed 0 and the measured tick length as the
        // servo goal time, which makes the time register authoritative and
        // eases the shaft between setpoints instead of sprinting to each one.
        let goal_time_ms = (dt * 1000.0) as u16;
        if yaw_position && let Some(raw) = self.yaw_pos.step(dt) {
            match self
                .bus
                .write_position(YAW_SERVO_ID, raw, goal_time_ms, 0)
                .await
            {
                Ok(()) => self.yaw_pos.written = Some(raw),
                Err(error) => {
                    println!("motion: yaw ramp write failed: {error:?}");
                    failed = true;
                }
            }
        }
        if !failed && let Some(raw) = self.pitch.step(dt) {
            match self
                .bus
                .write_position(PITCH_SERVO_ID, raw, goal_time_ms, 0)
                .await
            {
                Ok(()) => self.pitch.written = Some(raw),
                Err(error) => {
                    println!("motion: pitch ramp write failed: {error:?}");
                    failed = true;
                }
            }
        }
        if failed {
            self.abort_ramps();
            return;
        }

        if self.yaw_pwm {
            self.step_yaw_wheel(dt).await;
        }

        if self.yaw_pos.known && !self.yaw_pwm {
            self.pose.yaw_deg = raw_to_angle(self.yaw_pos.cmd_raw(), YAW_ZERO_RAW);
        }
        if self.pitch.known {
            self.pose.pitch_deg = raw_to_angle(self.pitch.cmd_raw(), PITCH_ZERO_RAW);
        }
        self.sync_driving();
    }

    async fn step_yaw_wheel(&mut self, dt: f32) {
        let target = f32::from(self.yaw_vel_target);
        let dv = (target - self.yaw_pwm_cmd).clamp(-YAW_VEL_ACCEL * dt, YAW_VEL_ACCEL * dt);
        self.yaw_pwm_cmd += dv;
        if target == 0.0 && self.yaw_pwm_cmd.abs() < POSE_DEADBAND {
            self.yaw_pwm_cmd = 0.0;
        }
        let duty = encode_pwm(round_signed(self.yaw_pwm_cmd));
        if self.yaw_pwm_sent != Some(duty) {
            match self
                .bus
                .write_u16(YAW_SERVO_ID, scs::ADDR_GOAL_TIME, duty)
                .await
            {
                Ok(()) => self.yaw_pwm_sent = Some(duty),
                Err(error) => {
                    println!("motion: yaw pwm write failed: {error:?}");
                    self.abort_ramps();
                    return;
                }
            }
        }
        if self.yaw_pwm_cmd == 0.0 && target == 0.0 {
            // Settle: one read gives the HUD and health an honest angle. Wheel
            // mode is kept, so the position loop cannot chase a stale goal.
            match self
                .bus
                .read_u16(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
                .await
            {
                Ok(raw) => {
                    self.pose.yaw_deg = raw_to_angle(raw, YAW_ZERO_RAW);
                    self.yaw_pos.reset(f32::from(raw));
                }
                Err(error) => println!("motion: yaw rest read failed: {error:?}"),
            }
        }
    }

    pub async fn stop(&mut self) -> Result<Pose, MotionError> {
        self.drive_deadline = None;
        self.yaw_vel_target = 0;
        self.pitch.active = false;

        if self.yaw_pwm {
            self.stop_yaw_drive().await?;
        } else if self.yaw_pos.active {
            self.stop_yaw_position().await?;
        }

        self.stop_pitch().await?;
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
        self.yaw_vel_target = 0;
        self.yaw_pwm_cmd = 0.0;
        self.yaw_pwm_sent = Some(0);
        self.bus
            .write_u16(YAW_SERVO_ID, scs::ADDR_GOAL_TIME, 0)
            .await?;
        let raw = self
            .read_u16_checked(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
            .await?;
        self.pose.yaw_deg = raw_to_angle(raw, YAW_ZERO_RAW);
        self.yaw_pos.reset(f32::from(raw));
        Ok(())
    }

    /// Halt a position-mode look ramp at the measured angle.
    async fn stop_yaw_position(&mut self) -> Result<(), MotionError> {
        let raw = self
            .read_u16_checked(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
            .await?;
        self.bus
            .write_position(YAW_SERVO_ID, raw, MOVE_TIME_MS, 0)
            .await?;
        self.yaw_pos.reset(f32::from(raw));
        self.yaw_pos.written = Some(raw);
        self.pose.yaw_deg = raw_to_angle(raw, YAW_ZERO_RAW);
        Ok(())
    }

    async fn stop_pitch(&mut self) -> Result<(), MotionError> {
        let raw = self
            .read_u16_checked(PITCH_SERVO_ID, scs::ADDR_PRESENT_POSITION)
            .await?;
        self.bus
            .write_position(PITCH_SERVO_ID, raw, MOVE_TIME_MS, 0)
            .await?;
        self.pitch.reset(f32::from(raw));
        self.pitch.written = Some(raw);
        self.pose.pitch_deg = raw_to_angle(raw, PITCH_ZERO_RAW);
        Ok(())
    }

    fn driving(&self) -> bool {
        self.yaw_pwm && (self.yaw_vel_target != 0 || self.yaw_pwm_cmd.abs() >= POSE_DEADBAND)
    }

    fn sync_driving(&mut self) {
        self.pose.spinning = self.driving();
        hud::set_pose(self.pose.yaw_deg, self.pose.pitch_deg, self.pose.spinning);
    }

    /// A ramp write failed. Do not hammer the bus inside the tick: leave a
    /// deadline in the past so the next tick runs the normal `stop` path,
    /// which can recover the servo rail once.
    fn abort_ramps(&mut self) {
        self.yaw_pos.active = false;
        self.pitch.active = false;
        self.yaw_vel_target = 0;
        self.drive_deadline = Some(Instant::now());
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
        // Re-seed a resting axis from the measurement; a running trajectory
        // keeps its own setpoint so the next tick does not step backwards.
        if !self.yaw_pwm && !self.yaw_pos.active {
            self.yaw_pos.reset(f32::from(yaw_raw));
        }
        if !self.pitch.active {
            self.pitch.reset(f32::from(pitch_raw));
        }
        hud::set_pose(self.pose.yaw_deg, self.pose.pitch_deg, self.driving());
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
    /// the servos back on, meaning the caller's previous writes were lost.
    async fn verify_bus(&mut self) -> Result<bool, MotionError> {
        match self
            .bus
            .read_u16(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
            .await
        {
            Ok(raw) => {
                self.pose.yaw_deg = raw_to_angle(raw, YAW_ZERO_RAW);
                if !self.yaw_pwm && !self.yaw_pos.active {
                    self.yaw_pos.reset(f32::from(raw));
                }
                Ok(false)
            }
            Err(MotionError::Uart | MotionError::Timeout) => {
                let cycled = self.recover_bus().await?;
                let raw = self
                    .bus
                    .read_u16(YAW_SERVO_ID, scs::ADDR_PRESENT_POSITION)
                    .await?;
                self.pose.yaw_deg = raw_to_angle(raw, YAW_ZERO_RAW);
                if !self.yaw_pwm && !self.yaw_pos.active {
                    self.yaw_pos.reset(f32::from(raw));
                }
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
        self.yaw_vel_target = 0;
        self.yaw_pwm_cmd = 0.0;
        self.yaw_pwm_sent = None;
        self.pose.spinning = false;
        self.drive_deadline = None;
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
            self.yaw_pos.reset(f32::from(yaw_raw));
            self.yaw_pos.written = Some(yaw_raw);
            self.pitch.reset(f32::from(pitch_raw));
            self.pitch.written = Some(pitch_raw);
            hud::set_pose(self.pose.yaw_deg, self.pose.pitch_deg, false);
            println!(
                "motion: servo power restored yaw={:.1} pitch={:.1}",
                self.pose.yaw_deg, self.pose.pitch_deg
            );
        } else {
            self.yaw_pos.forget();
            self.pitch.forget();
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
        self.yaw_vel_target = 0;
        self.yaw_pwm_cmd = 0.0;
        self.yaw_pwm_sent = None;
        self.yaw_pos.forget();
        self.pitch.forget();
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

/// `look` speed is raw steps/s, the same unit as the servo goal-speed
/// register; 0 keeps its old "maximum speed" meaning.
fn look_speed_vmax(speed: u16) -> f32 {
    if speed == 0 {
        1000.0
    } else {
        f32::from(speed.min(1000))
    }
}

/// `f32::round` is std-only; cast truncates toward zero, so bias before it.
fn round_signed(value: f32) -> i16 {
    if value >= 0.0 {
        (value + 0.5) as i16
    } else {
        (value - 0.5) as i16
    }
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
