//! Hop `Session`: connect, commands, health, media consumers.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI16, Ordering};
use std::time::Duration;

use nsh_core::prelude::*;
use stackchan_link::Device;
use stackchan_proto::control::Reply;
use tokio::time::{Instant, timeout};

use crate::health::{Health, Pose, map_health, map_pose};
use crate::media::MediaCtl;
use crate::runtime::{on_link, runtime};

const DEFAULT_HOST: &str = "stackchan.local";
const CONNECT_WAIT: Duration = Duration::from_secs(8);
const SPIN_REFRESH: Duration = Duration::from_millis(800);

thread_local! {
    static ACTIVE_MEDIA: std::cell::RefCell<Option<Arc<MediaCtl>>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn active_media() -> Option<Arc<MediaCtl>> {
    ACTIVE_MEDIA.with(|slot| slot.borrow().clone())
}

pub(crate) fn hop_err(code: &'static str) -> JsError {
    JsError::Error(code.to_owned()).with_code(code)
}

/// One hop peer. Last writer wins; a second `hello` (this app or `serve`) kicks the first.
#[class]
pub struct Session {
    device: Option<Device>,
    on_health: Option<Callback<Option<Health>>>,
    last_health: Option<Health>,
    pumping: bool,
    spin_yaw: Arc<AtomicI16>,
    spin_pitch: Arc<AtomicI16>,
    pumps_stop: Arc<AtomicBool>,
    media: Arc<MediaCtl>,
}

#[class]
impl Session {
    /// Idle; call [`Self::connect`] before commands.
    pub fn new() -> Self {
        let media = MediaCtl::new();
        ACTIVE_MEDIA.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&media)));
        Self {
            device: None,
            on_health: None,
            last_health: None,
            pumping: false,
            spin_yaw: Arc::new(AtomicI16::new(0)),
            spin_pitch: Arc::new(AtomicI16::new(0)),
            pumps_stop: Arc::new(AtomicBool::new(true)),
            media,
        }
    }

    /// Dial `host` (default `stackchan.local`). Empty string uses the default.
    pub async fn connect(this: Instance<Self>, host: String) -> Result<(), JsError> {
        this.with_mut(Self::disconnect_inner);
        let host = {
            let trimmed = host.trim();
            if trimmed.is_empty() {
                DEFAULT_HOST.to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        let device = on_link(async move { wait_for_hello(host).await }).await?;

        this.with_mut(|session| {
            session.pumps_stop.store(false, Ordering::Release);
            session.spin_yaw.store(0, Ordering::Release);
            session.spin_pitch.store(0, Ordering::Release);
            let spin_yaw = Arc::clone(&session.spin_yaw);
            let spin_pitch = Arc::clone(&session.spin_pitch);
            let pumps_stop = Arc::clone(&session.pumps_stop);
            let watchdog = device.clone();
            runtime().spawn(async move {
                loop {
                    tokio::time::sleep(SPIN_REFRESH).await;
                    if pumps_stop.load(Ordering::Acquire) {
                        break;
                    }
                    let yaw = spin_yaw.load(Ordering::Relaxed);
                    let pitch = spin_pitch.load(Ordering::Relaxed);
                    if yaw != 0 || pitch != 0 {
                        let _ = watchdog.spin(yaw, pitch).await;
                    }
                }
            });
            session.media.attach(device.clone());
            session.device = Some(device);
        });
        start_health_pump(this);
        Ok(())
    }

    /// Drop the hop socket. Firmware 10 s idle follows if nothing else hellos.
    pub fn disconnect(&mut self) {
        self.disconnect_inner();
    }

    /// Health listener. `null` = stale or no session.
    pub fn on_health(&mut self, #[args(health)] listener: Callback<Option<Health>>) {
        self.on_health = Some(listener);
    }

    /// Fresh health, or `null`.
    #[getter]
    pub fn health(&self) -> Option<Health> {
        self.snapshot_health()
    }

    /// Whether `hello` has a fresh health.
    #[getter]
    pub fn connected(&self) -> bool {
        self.device
            .as_ref()
            .is_some_and(|device| device.health().is_some())
    }

    /// Last resolved hop target, empty when down.
    #[getter]
    pub fn target(&self) -> String {
        self.device.as_ref().map(Device::target).unwrap_or_default()
    }

    /// Absolute look. `speed` omitted uses the hop default.
    pub async fn look(
        this: Instance<Self>,
        yaw_deg: f32,
        pitch_deg: f32,
        speed: Option<u16>,
    ) -> Result<Pose, JsError> {
        let device = require_device(&this)?;
        this.with(|session| {
            session.spin_yaw.store(0, Ordering::Release);
            session.spin_pitch.store(0, Ordering::Release);
        });
        on_link(async move { pose_reply(device.look(yaw_deg, pitch_deg, speed).await) }).await
    }

    /// Velocity drive. Each axis `-1000..=1000`; omitted pitch is 0.
    /// Non-zero is refreshed every 800 ms until `stop` / `home` / `look` / disconnect.
    pub async fn spin(
        this: Instance<Self>,
        yaw_vel: i16,
        pitch_vel: Option<i16>,
    ) -> Result<Pose, JsError> {
        let device = require_device(&this)?;
        let pitch_vel = pitch_vel.unwrap_or(0);
        this.with(|session| {
            session.spin_yaw.store(yaw_vel, Ordering::Release);
            session.spin_pitch.store(pitch_vel, Ordering::Release);
        });
        on_link(async move { pose_reply(device.spin(yaw_vel, pitch_vel).await) }).await
    }

    /// Stop yaw PWM and pitch slew.
    pub async fn stop(this: Instance<Self>) -> Result<Pose, JsError> {
        let device = require_device(&this)?;
        this.with(|session| {
            session.spin_yaw.store(0, Ordering::Release);
            session.spin_pitch.store(0, Ordering::Release);
        });
        on_link(async move { pose_reply(device.stop().await) }).await
    }

    /// `look(0, 45)`.
    pub async fn home(this: Instance<Self>) -> Result<Pose, JsError> {
        let device = require_device(&this)?;
        this.with(|session| {
            session.spin_yaw.store(0, Ordering::Release);
            session.spin_pitch.store(0, Ordering::Release);
        });
        on_link(async move { pose_reply(device.home().await) }).await
    }

    /// Face RGB, 0–255 per channel.
    pub async fn rgb(this: Instance<Self>, r: u16, g: u16, b: u16) -> Result<(), JsError> {
        let device = require_device(&this)?;
        let r = byte(r)?;
        let g = byte(g)?;
        let b = byte(b)?;
        on_link(async move { ack_reply(device.rgb(r, g, b).await) }).await
    }

    /// Speaker downlink gate. Also holds the hop audio `media` track.
    pub async fn ptt(this: Instance<Self>, on: bool) -> Result<(), JsError> {
        let device = require_device(&this)?;
        this.with(|session| session.media.set_ptt(on));
        on_link(async move { ack_reply(device.ptt(on).await) }).await
    }

    /// VGA still. JPEG stays in nshm; preview/copy/save never enter JS.
    pub async fn still(this: Instance<Self>) -> Result<(), JsError> {
        let media = this.with(|session| Arc::clone(&session.media));
        let jpeg = on_link(async move { media.capture_still().await }).await?;
        crate::still::hold(jpeg)
    }
}

impl Session {
    fn disconnect_inner(&mut self) {
        self.spin_yaw.store(0, Ordering::Release);
        self.spin_pitch.store(0, Ordering::Release);
        self.pumps_stop.store(true, Ordering::Release);
        self.media.detach();
        self.last_health = None;
        if let Some(listener) = &self.on_health {
            listener.post(None);
        }
        let Some(device) = self.device.take() else {
            return;
        };
        runtime().spawn(async move {
            let _ = timeout(Duration::from_millis(400), device.stop()).await;
            device.shutdown();
        });
    }

    fn snapshot_health(&self) -> Option<Health> {
        let device = self.device.as_ref()?;
        let view = device.health()?;
        let (udp_rx, udp_drops) = device.udp_stats();
        Some(map_health(view, udp_rx, udp_drops))
    }

    fn emit_health(&mut self) {
        let next = self.snapshot_health();
        if next == self.last_health {
            return;
        }
        self.last_health.clone_from(&next);
        if let Some(listener) = &self.on_health {
            listener.post(next);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.disconnect_inner();
    }
}

fn start_health_pump(this: Instance<Session>) {
    let already = this.with(|session| session.pumping);
    if already {
        return;
    }
    this.with_mut(|session| session.pumping = true);
    spawn({
        let this = this.clone();
        async move {
            loop {
                timer(Duration::from_millis(250)).await;
                if this.is_disposed() {
                    break;
                }
                this.with_mut(Session::emit_health);
            }
        }
    });
}

fn require_device(this: &Instance<Session>) -> Result<Device, JsError> {
    this.with(|session| session.device.clone())
        .ok_or_else(|| hop_err("device"))
}

fn byte(value: u16) -> Result<u8, JsError> {
    u8::try_from(value).map_err(|_| hop_err("cmd"))
}

fn pose_reply(result: anyhow::Result<Reply>) -> Result<Pose, JsError> {
    match result {
        Err(_) => Err(hop_err("device")),
        Ok(Reply::Error(code)) => Err(hop_err(code.as_str())),
        Ok(Reply::Pose(pose)) => Ok(map_pose(pose)),
        Ok(_) => Err(hop_err("device")),
    }
}

pub(crate) fn ack_reply(result: anyhow::Result<Reply>) -> Result<(), JsError> {
    match result {
        Err(_) => Err(hop_err("device")),
        Ok(Reply::Error(code)) => Err(hop_err(code.as_str())),
        Ok(Reply::Ack) => Ok(()),
        Ok(_) => Err(hop_err("device")),
    }
}

async fn wait_for_hello(host: String) -> Result<Device, JsError> {
    let device = Device::spawn(host);
    let deadline = Instant::now() + CONNECT_WAIT;
    loop {
        if device.health().is_some() {
            return Ok(device);
        }
        if Instant::now() >= deadline {
            let _ = timeout(Duration::from_millis(400), device.stop()).await;
            device.shutdown();
            return Err(hop_err("device"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
