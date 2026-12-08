//! Hop `Session`: connect, commands, health. No JPEG view, no PCM.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI16, Ordering};
use std::time::Duration;

use nsh_core::prelude::*;
use stackchan_link::Device;
use stackchan_proto::control::Reply;
use tokio::time::{Instant, timeout};

use crate::health::{Health, Pose, map_health, map_pose};
use crate::runtime::{on_link, runtime};

const DEFAULT_HOST: &str = "stackchan.local";
const CONNECT_WAIT: Duration = Duration::from_secs(8);
const SPIN_REFRESH: Duration = Duration::from_millis(800);
const STILL_WAIT: Duration = Duration::from_secs(10);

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
    spin_vel: Arc<AtomicI16>,
    pumps_stop: Arc<AtomicBool>,
}

#[class]
impl Session {
    /// Idle; call [`Self::connect`] before commands.
    pub fn new() -> Self {
        Self {
            device: None,
            on_health: None,
            last_health: None,
            pumping: false,
            spin_vel: Arc::new(AtomicI16::new(0)),
            pumps_stop: Arc::new(AtomicBool::new(true)),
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
            session.spin_vel.store(0, Ordering::Release);
            let spin_vel = Arc::clone(&session.spin_vel);
            let pumps_stop = Arc::clone(&session.pumps_stop);
            let watchdog = device.clone();
            runtime().spawn(async move {
                loop {
                    tokio::time::sleep(SPIN_REFRESH).await;
                    if pumps_stop.load(Ordering::Acquire) {
                        break;
                    }
                    let vel = spin_vel.load(Ordering::Relaxed);
                    if vel != 0 {
                        let _ = watchdog.spin(vel).await;
                    }
                }
            });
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
        on_link(async move { pose_reply(device.look(yaw_deg, pitch_deg, speed).await) }).await
    }

    /// Yaw PWM. Non-zero is refreshed every 800 ms until `stop` / `home` / disconnect.
    pub async fn spin(this: Instance<Self>, yaw_vel: i16) -> Result<Pose, JsError> {
        let device = require_device(&this)?;
        this.with(|session| session.spin_vel.store(yaw_vel, Ordering::Release));
        on_link(async move { pose_reply(device.spin(yaw_vel).await) }).await
    }

    /// Stop yaw PWM.
    pub async fn stop(this: Instance<Self>) -> Result<Pose, JsError> {
        let device = require_device(&this)?;
        this.with(|session| session.spin_vel.store(0, Ordering::Release));
        on_link(async move { pose_reply(device.stop().await) }).await
    }

    /// `look(0, 45)`.
    pub async fn home(this: Instance<Self>) -> Result<Pose, JsError> {
        let device = require_device(&this)?;
        this.with(|session| session.spin_vel.store(0, Ordering::Release));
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

    /// Speaker downlink gate.
    pub async fn ptt(this: Instance<Self>, on: bool) -> Result<(), JsError> {
        let device = require_device(&this)?;
        on_link(async move { ack_reply(device.ptt(on).await) }).await
    }

    /// VGA JPEG. Turns camera on for the shot, then off (no LiveJpeg yet).
    pub async fn still(this: Instance<Self>) -> Result<Vec<u8>, JsError> {
        let device = require_device(&this)?;
        on_link(async move { capture_still(device).await }).await
    }
}

impl Session {
    fn disconnect_inner(&mut self) {
        self.spin_vel.store(0, Ordering::Release);
        self.pumps_stop.store(true, Ordering::Release);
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
        self.device
            .as_ref()
            .and_then(Device::health)
            .map(map_health)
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

fn ack_reply(result: anyhow::Result<Reply>) -> Result<(), JsError> {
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

async fn capture_still(device: Device) -> Result<Vec<u8>, JsError> {
    device.set_jpeg_live(true);
    device.clear_jpeg();
    let mut jpeg_rx = device.subscribe_jpeg();
    if ack_reply(device.media(true, false).await).is_err() {
        device.set_jpeg_live(false);
        return Err(hop_err("camera"));
    }
    let still_fut = device.still();
    tokio::pin!(still_fut);
    let mut best = None;
    let mut still_pending = true;
    let mut fail: Option<&'static str> = None;
    let jpeg = timeout(STILL_WAIT, async {
        loop {
            tokio::select! {
                changed = jpeg_rx.changed() => {
                    if changed.is_err() {
                        return best;
                    }
                    if let Some(frame) = jpeg_rx.borrow().clone() {
                        if still_frame(&frame) {
                            best = Some(frame);
                            if !still_pending {
                                return best;
                            }
                        }
                    }
                }
                result = &mut still_fut, if still_pending => {
                    still_pending = false;
                    match result {
                        Ok(Reply::Ack) => {
                            if let Some(frame) = jpeg_rx.borrow().clone() {
                                if still_frame(&frame) {
                                    return Some(frame);
                                }
                            }
                        }
                        Ok(Reply::Error(code)) => {
                            fail = Some(code.as_str());
                            return None;
                        }
                        _ => return None,
                    }
                }
            }
        }
    })
    .await
    .ok()
    .flatten();
    device.set_jpeg_live(false);
    let _ = device.media(false, false).await;
    if let Some(code) = fail {
        return Err(hop_err(code));
    }
    jpeg.ok_or_else(|| hop_err("camera"))
}

fn still_frame(jpeg: &[u8]) -> bool {
    jpeg_size(jpeg) == Some((640, 480))
}

fn jpeg_size(jpeg: &[u8]) -> Option<(u16, u16)> {
    let mut index = 2;
    while index + 4 <= jpeg.len() {
        if jpeg[index] != 0xFF {
            index += 1;
            continue;
        }
        let marker = jpeg[index + 1];
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            index += 2;
            continue;
        }
        let len = u16::from_be_bytes([jpeg[index + 2], jpeg[index + 3]]) as usize;
        if len < 2 || index + 2 + len > jpeg.len() {
            return None;
        }
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) {
            if len < 7 {
                return None;
            }
            let height = u16::from_be_bytes([jpeg[index + 5], jpeg[index + 6]]);
            let width = u16::from_be_bytes([jpeg[index + 7], jpeg[index + 8]]);
            return Some((width, height));
        }
        index += 2 + len;
    }
    None
}
