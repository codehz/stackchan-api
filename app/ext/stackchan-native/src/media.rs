//! Camera/audio `media` wants and live JPEG decode. Hop I/O stays on tokio.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nsh_core::prelude::JsError;
use stackchan_link::Device;
use stackchan_proto::control::Reply;
use tokio::sync::watch;
use tokio::time::timeout;

use crate::pcm::PcmEngine;
use crate::runtime::runtime;
use crate::session::{ack_reply, hop_err};

const MEDIA_GRACE: Duration = Duration::from_secs(10);
const WATCHDOG: Duration = Duration::from_millis(200);
const STILL_WAIT: Duration = Duration::from_secs(10);
const FAIL_BACKOFF: Duration = Duration::from_secs(2);

/// Latest live frame, RGBA8, not a VGA still.
#[derive(Clone, Debug)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<[u8]>,
}

impl PartialEq for RgbaFrame {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width
            && self.height == other.height
            && Arc::ptr_eq(&self.pixels, &other.pixels)
    }
}

pub struct MediaCtl {
    device: watch::Sender<Option<Device>>,
    decoded: watch::Sender<Option<RgbaFrame>>,
    capturing: watch::Sender<bool>,
    stop: watch::Sender<bool>,
    epoch: AtomicU64,
    camera_views: AtomicUsize,
    listen_views: AtomicUsize,
    still_holds: AtomicUsize,
    ptt: AtomicBool,
    muted: AtomicBool,
    visible: AtomicBool,
    last_cam: Mutex<Option<Instant>>,
    last_aud: Mutex<Option<Instant>>,
    applied: Mutex<Applied>,
    pcm: PcmEngine,
}

struct Applied {
    camera: bool,
    audio: bool,
    last_fail: Option<Instant>,
}

impl MediaCtl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            device: watch::channel(None).0,
            decoded: watch::channel(None).0,
            capturing: watch::channel(false).0,
            stop: watch::channel(true).0,
            epoch: AtomicU64::new(0),
            camera_views: AtomicUsize::new(0),
            listen_views: AtomicUsize::new(0),
            still_holds: AtomicUsize::new(0),
            ptt: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            visible: AtomicBool::new(true),
            last_cam: Mutex::new(None),
            last_aud: Mutex::new(None),
            applied: Mutex::new(Applied {
                camera: false,
                audio: false,
                last_fail: None,
            }),
            pcm: PcmEngine::new(),
        })
    }

    pub fn attach(self: &Arc<Self>, device: Device) {
        let epoch = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        self.stop.send_replace(false);
        self.device.send_replace(Some(device));
        let ctl = Arc::clone(self);
        runtime().spawn(async move { ctl.watchdog(epoch).await });
        let ctl = Arc::clone(self);
        runtime().spawn(async move { ctl.jpeg_loop(epoch).await });
        let ctl = Arc::clone(self);
        runtime().spawn(async move { ctl.pcm_loop(epoch).await });
        self.kick();
    }

    pub fn detach(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.stop.send_replace(true);
        self.ptt.store(false, Ordering::Release);
        self.still_holds.store(0, Ordering::Release);
        self.capturing.send_replace(false);
        self.device.send_replace(None);
        self.decoded.send_replace(None);
        self.pcm.stop_all();
        *self.last_cam.lock().expect("media last_cam") = None;
        *self.last_aud.lock().expect("media last_aud") = None;
        *self.applied.lock().expect("media applied") = Applied {
            camera: false,
            audio: false,
            last_fail: None,
        };
    }

    pub fn add_view(self: &Arc<Self>) {
        self.camera_views.fetch_add(1, Ordering::AcqRel);
        self.stamp_cam();
        self.kick();
    }

    pub fn remove_view(self: &Arc<Self>) {
        let _ = self
            .camera_views
            .try_update(Ordering::AcqRel, Ordering::Relaxed, |n| {
                Some(n.saturating_sub(1))
            });
        self.kick();
    }

    pub fn set_visible(self: &Arc<Self>, visible: bool) {
        let was = self.visible.swap(visible, Ordering::AcqRel);
        if visible {
            self.stamp_cam();
            self.stamp_aud();
        }
        if was != visible {
            self.kick();
        }
    }

    pub fn add_listen(self: &Arc<Self>) {
        self.listen_views.fetch_add(1, Ordering::AcqRel);
        self.stamp_aud();
        self.kick();
    }

    pub fn remove_listen(self: &Arc<Self>) {
        let _ = self
            .listen_views
            .try_update(Ordering::AcqRel, Ordering::Relaxed, |n| {
                Some(n.saturating_sub(1))
            });
        self.kick();
    }

    pub fn set_muted(self: &Arc<Self>, muted: bool) {
        let was = self.muted.swap(muted, Ordering::AcqRel);
        if !muted {
            self.stamp_aud();
        }
        if was != muted {
            self.kick();
        }
    }

    pub fn set_ptt(self: &Arc<Self>, on: bool) {
        self.ptt.store(on, Ordering::Release);
        if on {
            self.stamp_aud();
        }
        self.kick();
    }

    pub fn subscribe_decoded(&self) -> watch::Receiver<Option<RgbaFrame>> {
        self.decoded.subscribe()
    }

    pub fn subscribe_capturing(&self) -> watch::Receiver<bool> {
        self.capturing.subscribe()
    }

    pub async fn capture_still(self: Arc<Self>) -> Result<Vec<u8>, JsError> {
        let device = self
            .device
            .borrow()
            .clone()
            .ok_or_else(|| hop_err("device"))?;
        self.still_holds.fetch_add(1, Ordering::AcqRel);
        self.capturing.send_replace(true);
        self.decoded.send_replace(None);
        let _guard = StillHold {
            ctl: Arc::clone(&self),
        };
        if !self.ensure_camera().await {
            return Err(hop_err("camera"));
        }
        device.clear_jpeg();
        let mut jpeg_rx = device.subscribe_jpeg();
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
        if let Some(code) = fail {
            return Err(hop_err(code));
        }
        jpeg.ok_or_else(|| hop_err("camera"))
    }

    fn stamp_cam(&self) {
        if self.camera_views.load(Ordering::Relaxed) > 0 && self.visible.load(Ordering::Relaxed) {
            *self.last_cam.lock().expect("media last_cam") = Some(Instant::now());
        }
    }

    fn stamp_aud(&self) {
        if self.ptt.load(Ordering::Relaxed) || self.listen_now() {
            *self.last_aud.lock().expect("media last_aud") = Some(Instant::now());
        }
    }

    fn listen_now(&self) -> bool {
        self.listen_views.load(Ordering::Relaxed) > 0
            && self.visible.load(Ordering::Relaxed)
            && !self.muted.load(Ordering::Relaxed)
    }

    fn kick(self: &Arc<Self>) {
        let ctl = Arc::clone(self);
        runtime().spawn(async move {
            ctl.apply(false).await;
        });
    }

    async fn ensure_camera(&self) -> bool {
        for attempt in 0..2 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            self.apply(true).await;
            if self.applied.lock().expect("media applied").camera {
                return true;
            }
        }
        false
    }

    fn want_camera(&self, now: Instant) -> bool {
        let still = self.still_holds.load(Ordering::Relaxed) > 0;
        let live =
            self.camera_views.load(Ordering::Relaxed) > 0 && self.visible.load(Ordering::Relaxed);
        let last = *self.last_cam.lock().expect("media last_cam");
        want_camera(still, live, last, now)
    }

    fn want_audio(&self, now: Instant) -> bool {
        let last = *self.last_aud.lock().expect("media last_aud");
        want_audio(
            self.ptt.load(Ordering::Relaxed),
            self.listen_now(),
            last,
            now,
        )
    }

    async fn apply(&self, ignore_fail: bool) {
        let Some(device) = self.device.borrow().clone() else {
            self.pcm.sync(None, false, false);
            return;
        };
        let now = Instant::now();
        if self.want_camera(now) {
            self.stamp_cam();
        }
        self.stamp_aud();
        let want_cam = self.want_camera(now);
        let want_aud = self.want_audio(now);
        let ptt = self.ptt.load(Ordering::Relaxed);
        let listen = self.listen_now();
        device.set_jpeg_live(want_cam);
        if !want_cam {
            self.decoded.send_replace(None);
        }
        self.pcm.sync(Some(&device), listen, ptt);
        {
            let state = self.applied.lock().expect("media applied");
            if want_cam == state.camera && want_aud == state.audio {
                return;
            }
            if !ignore_fail
                && state
                    .last_fail
                    .is_some_and(|at| now.saturating_duration_since(at) < FAIL_BACKOFF)
            {
                return;
            }
        }
        match ack_reply(device.media(want_cam, want_aud).await) {
            Ok(()) => {
                let mut state = self.applied.lock().expect("media applied");
                state.camera = want_cam;
                state.audio = want_aud;
                state.last_fail = None;
            }
            Err(_) => {
                self.applied.lock().expect("media applied").last_fail = Some(Instant::now());
            }
        }
    }

    async fn watchdog(&self, epoch: u64) {
        loop {
            if self.epoch.load(Ordering::Acquire) != epoch {
                return;
            }
            tokio::select! {
                _ = until_stop(&self.stop) => return,
                _ = tokio::time::sleep(WATCHDOG) => {
                    if self.epoch.load(Ordering::Acquire) != epoch {
                        return;
                    }
                    self.apply(false).await;
                }
            }
        }
    }

    async fn jpeg_loop(&self, epoch: u64) {
        let mut device_rx = self.device.subscribe();
        loop {
            if self.epoch.load(Ordering::Acquire) != epoch || *self.stop.borrow() {
                return;
            }
            let device = device_rx.borrow().clone();
            let Some(device) = device else {
                self.decoded.send_replace(None);
                tokio::select! {
                    _ = until_stop(&self.stop) => return,
                    changed = device_rx.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    }
                }
                continue;
            };
            let mut jpeg_rx = device.subscribe_jpeg();
            loop {
                if self.epoch.load(Ordering::Acquire) != epoch {
                    return;
                }
                tokio::select! {
                    _ = until_stop(&self.stop) => return,
                    changed = device_rx.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        break;
                    }
                    changed = jpeg_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        match jpeg_rx.borrow().clone() {
                            None => {
                                self.decoded.send_replace(None);
                            }
                            Some(jpeg) => {
                                if let Some(frame) = decode_live_jpeg(&jpeg) {
                                    self.decoded.send_replace(Some(frame));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    async fn pcm_loop(&self, epoch: u64) {
        let mut device_rx = self.device.subscribe();
        loop {
            if self.epoch.load(Ordering::Acquire) != epoch || *self.stop.borrow() {
                self.pcm.stop_all();
                return;
            }
            let device = device_rx.borrow().clone();
            let Some(device) = device else {
                self.pcm.sync(None, false, false);
                tokio::select! {
                    _ = until_stop(&self.stop) => {
                        self.pcm.stop_all();
                        return;
                    }
                    changed = device_rx.changed() => {
                        if changed.is_err() {
                            self.pcm.stop_all();
                            return;
                        }
                    }
                }
                continue;
            };
            let mut pcm_rx = device.subscribe_pcm();
            loop {
                if self.epoch.load(Ordering::Acquire) != epoch {
                    self.pcm.stop_all();
                    return;
                }
                tokio::select! {
                    _ = until_stop(&self.stop) => {
                        self.pcm.stop_all();
                        return;
                    }
                    changed = device_rx.changed() => {
                        if changed.is_err() {
                            self.pcm.stop_all();
                            return;
                        }
                        break;
                    }
                    frame = pcm_rx.recv() => {
                        match frame {
                            Ok(pcm) => {
                                if self.listen_now() {
                                    self.pcm.push_uplink(&pcm);
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        }
    }
}

struct StillHold {
    ctl: Arc<MediaCtl>,
}

impl Drop for StillHold {
    fn drop(&mut self) {
        self.ctl.still_holds.fetch_sub(1, Ordering::AcqRel);
        self.ctl.capturing.send_replace(false);
        let live = self.ctl.camera_views.load(Ordering::Relaxed) > 0
            && self.ctl.visible.load(Ordering::Relaxed);
        if !live {
            *self.ctl.last_cam.lock().expect("media last_cam") = None;
        }
        self.ctl.kick();
    }
}

async fn until_stop(stop: &watch::Sender<bool>) {
    let mut rx = stop.subscribe();
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

pub(crate) fn want_camera(
    still: bool,
    live: bool,
    last_cam: Option<Instant>,
    now: Instant,
) -> bool {
    still || live || last_cam.is_some_and(|at| now.duration_since(at) < MEDIA_GRACE)
}

pub(crate) fn want_audio(ptt: bool, listen: bool, last_aud: Option<Instant>, now: Instant) -> bool {
    ptt || listen || last_aud.is_some_and(|at| now.duration_since(at) < MEDIA_GRACE)
}

pub(crate) fn decode_live_jpeg(jpeg: &[u8]) -> Option<RgbaFrame> {
    if still_frame(jpeg) {
        return None;
    }
    decode_jpeg(jpeg)
}

pub(crate) fn decode_jpeg(jpeg: &[u8]) -> Option<RgbaFrame> {
    let img = image::load_from_memory(jpeg).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    Some(RgbaFrame {
        width,
        height,
        pixels: img.into_raw().into(),
    })
}

pub(crate) fn still_frame(jpeg: &[u8]) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, ImageEncoder, Rgb, RgbImage};
    use std::io::Cursor;

    #[test]
    fn camera_off_without_consumers() {
        let now = Instant::now();
        assert!(!want_camera(false, false, None, now));
    }

    #[test]
    fn camera_on_while_live_or_still() {
        let now = Instant::now();
        assert!(want_camera(true, false, None, now));
        assert!(want_camera(false, true, None, now));
    }

    #[test]
    fn camera_grace_then_off() {
        let now = Instant::now();
        assert!(want_camera(
            false,
            false,
            Some(now - Duration::from_secs(1)),
            now
        ));
        assert!(!want_camera(
            false,
            false,
            Some(now - Duration::from_secs(11)),
            now
        ));
    }

    #[test]
    fn still_end_without_live_skips_grace() {
        let now = Instant::now();
        assert!(!want_camera(false, false, None, now));
    }

    #[test]
    fn audio_off_without_consumers() {
        let now = Instant::now();
        assert!(!want_audio(false, false, None, now));
    }

    #[test]
    fn audio_on_while_listen_or_ptt() {
        let now = Instant::now();
        assert!(want_audio(true, false, None, now));
        assert!(want_audio(false, true, None, now));
    }

    #[test]
    fn audio_grace_then_off() {
        let now = Instant::now();
        assert!(want_audio(
            false,
            false,
            Some(now - Duration::from_secs(1)),
            now
        ));
        assert!(!want_audio(
            false,
            false,
            Some(now - Duration::from_secs(11)),
            now
        ));
    }

    #[test]
    fn decode_skips_vga_and_keeps_qvga() {
        let qvga = encode_jpeg(320, 240);
        let frame = decode_live_jpeg(&qvga).expect("qvga");
        assert_eq!((frame.width, frame.height), (320, 240));
        assert_eq!(frame.pixels.len(), 320 * 240 * 4);

        let vga = encode_jpeg(640, 480);
        assert!(decode_live_jpeg(&vga).is_none());
    }

    fn encode_jpeg(width: u32, height: u32) -> Vec<u8> {
        let img = RgbImage::from_pixel(width, height, Rgb([10, 20, 30]));
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(Cursor::new(&mut out))
            .write_image(img.as_raw(), width, height, ExtendedColorType::Rgb8)
            .unwrap();
        out
    }
}
