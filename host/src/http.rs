//! Relay HTTP: `/v1` control, snapshot, WebRTC offer, viewer.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use stackchan_link::Device;
use stackchan_proto::control::Reply;
use stackchan_proto::PCM_BYTES;

use crate::health_json::{device_error, health_json, pose_body, pose_value, rate_limited};
use crate::rtc::MediaHub;

const VIEWER: &str = include_str!("viewer.html");
const MEDIA_GRACE: Duration = Duration::from_secs(10);
/// Minimum spacing between drive commands sent to the device. Joystick pointer
/// events arrive faster than the SCS bus plus hop round trip can retire.
const DRIVE_INTERVAL: Duration = Duration::from_millis(50);
/// A yaw drive not refreshed for this long is stopped by the relay; the
/// firmware 10 s watchdog stays the backstop.
const DRIVE_STALE: Duration = Duration::from_secs(2);

pub struct App {
    pub device: Device,
    pub media: Arc<MediaHub>,
    pub ptt: Arc<AtomicBool>,
    drive: Mutex<DriveGate>,
    snapshot_holds: AtomicUsize,
    capture_holds: AtomicUsize,
    media_state: Mutex<MediaState>,
}

#[derive(Clone, Copy)]
struct DriveCmd {
    yaw_vel: i16,
    pitch_deg: f32,
}

struct DriveGate {
    /// When the last drive datagram was sent; `None` after look/stop/home.
    last_sent: Option<Instant>,
    /// Last yaw velocity sent, so a release always bypasses the rate limit.
    yaw_vel: i16,
    /// Latest value that arrived inside the interval; sent on a later tick.
    pending: Option<DriveCmd>,
}

struct MediaState {
    camera: bool,
    audio: bool,
    last_cam: Option<Instant>,
    last_aud: Option<Instant>,
    last_fail: Option<Instant>,
}

impl App {
    pub fn new(device: Device, media: Arc<MediaHub>, ptt: Arc<AtomicBool>) -> Self {
        Self {
            device,
            media,
            ptt,
            drive: Mutex::new(DriveGate {
                last_sent: None,
                yaw_vel: 0,
                pending: None,
            }),
            snapshot_holds: AtomicUsize::new(0),
            capture_holds: AtomicUsize::new(0),
            media_state: Mutex::new(MediaState {
                camera: false,
                audio: false,
                last_cam: None,
                last_aud: None,
                last_fail: None,
            }),
        }
    }

    async fn sync_media(&self) {
        self.apply_media(false).await;
    }

    /// One `media` at a time. Watchdog does not stack during a snapshot.
    async fn ensure_camera(&self) -> bool {
        for attempt in 0..2 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            self.apply_media(true).await;
            if self.camera_on().await {
                return true;
            }
        }
        false
    }

    async fn apply_media(&self, ignore_fail: bool) {
        let peers = self.media.peer_count();
        let snap = self.snapshot_holds.load(Ordering::Relaxed) > 0;
        let cap = self.capture_holds.load(Ordering::Relaxed) > 0;
        let ptt = self.ptt.load(Ordering::Relaxed);
        let mut state = self.media_state.lock().await;
        let now = Instant::now();
        if peers > 0 {
            state.last_cam = Some(now);
            state.last_aud = Some(now);
        } else if cap || ptt {
            state.last_aud = Some(now);
        }
        let want_cam = snap
            || peers > 0
            || state
                .last_cam
                .is_some_and(|at| now.duration_since(at) < MEDIA_GRACE);
        let want_aud = cap
            || ptt
            || peers > 0
            || state
                .last_aud
                .is_some_and(|at| now.duration_since(at) < MEDIA_GRACE);
        self.device.set_jpeg_live(want_cam);
        if want_cam == state.camera && want_aud == state.audio {
            return;
        }
        if !ignore_fail && snap {
            return;
        }
        if !ignore_fail
            && state
                .last_fail
                .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(2))
        {
            return;
        }
        eprintln!(
            "media: set camera {want_cam} audio {want_aud} (was {} {})",
            state.camera, state.audio
        );
        match self.device.media(want_cam, want_aud).await {
            Ok(reply) if device_error(&reply).is_none() => {
                state.camera = want_cam;
                state.audio = want_aud;
                state.last_fail = None;
                eprintln!("media: ack camera={want_cam} audio={want_aud}");
            }
            Ok(reply) => {
                state.last_fail = Some(Instant::now());
                if let Some(code) = device_error(&reply) {
                    eprintln!("media: device {code}");
                }
            }
            Err(error) => {
                state.last_fail = Some(Instant::now());
                eprintln!("media: {error:#}");
            }
        }
    }

    async fn camera_on(&self) -> bool {
        self.media_state.lock().await.camera
    }

    /// Drop any pending joystick drive; an absolute pose or stop supersedes it.
    async fn clear_drive(&self) {
        let mut gate = self.drive.lock().await;
        gate.last_sent = None;
        gate.yaw_vel = 0;
        gate.pending = None;
    }
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/v1/health", get(health))
        .route("/v1/pose", get(pose))
        .route("/v1/camera/snapshot", get(snapshot))
        .route("/v1/motion/look", post(look))
        .route("/v1/motion/drive", post(drive))
        .route("/v1/motion/stop", post(stop))
        .route("/v1/motion/home", post(home))
        .route("/v1/rgb", put(rgb))
        .route("/v1/audio/ptt", post(ptt))
        .route("/v1/audio/capture", get(capture))
        .route("/v1/audio/play", post(play))
        .route("/v1/webrtc/offer", post(offer))
        .with_state(app)
}

async fn index() -> Html<&'static str> {
    Html(VIEWER)
}

/// True when `jpeg` is a 640x480 frame (the firmware's still size), read from
/// the SOF marker without decoding pixels.
fn still_frame(jpeg: &[u8]) -> bool {
    jpeg_size(jpeg) == Some((640, 480))
}

fn jpeg_size(jpeg: &[u8]) -> Option<(u16, u16)> {
    let mut index = 2; // SOI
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

async fn health(State(app): State<Arc<App>>) -> Response {
    let Some(view) = app.device.health() else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "device");
    };
    let mut body = health_json(&view);
    let (frames, drops) = app.device.udp_stats();
    body["relay"] = json!({
        "device": app.device.target(),
        "connected": true,
        "udp_rx_fps": frames,
        "udp_drops": drops,
        "webrtc_peers": app.media.peer_count(),
    });
    no_store(Json(body).into_response())
}

async fn pose(State(app): State<Arc<App>>) -> Response {
    let Some(pose) = app.device.pose() else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "device");
    };
    no_store(Json(pose_value(pose)).into_response())
}

async fn snapshot(State(app): State<Arc<App>>) -> Response {
    let started = Instant::now();
    eprintln!("snapshot: still");
    app.snapshot_holds.fetch_add(1, Ordering::AcqRel);
    app.device.clear_jpeg();
    let mut jpeg_rx = app.device.subscribe_jpeg();
    // Serial `camera test` waits 1 s between park and enable. Hop retries
    // live here, one `media` per second, not in a 200 ms watchdog loop.
    let hot = app.ensure_camera().await;
    let jpeg = if hot {
        let still_fut = app.device.still();
        tokio::pin!(still_fut);
        let mut best = None;
        let mut still_pending = true;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                tokio::select! {
                    changed = jpeg_rx.changed() => {
                        if changed.is_err() {
                            return best;
                        }
                        if let Some(jpeg) = jpeg_rx.borrow().clone() {
                            if still_frame(&jpeg) {
                                best = Some(jpeg);
                                if !still_pending {
                                    return best;
                                }
                            }
                        }
                    }
                    result = &mut still_fut, if still_pending => {
                        still_pending = false;
                        match result {
                            Ok(reply) if device_error(&reply).is_none() => {
                                // The still JPEG is sent just after the ack, so
                                // wait for a 640x480 frame; an older live QVGA
                                // frame is never a snapshot.
                                if let Some(jpeg) = jpeg_rx.borrow().clone() {
                                    if still_frame(&jpeg) {
                                        best = Some(jpeg);
                                        return best;
                                    }
                                }
                            }
                            Ok(reply) => {
                                if let Some(code) = device_error(&reply) {
                                    eprintln!("snapshot: device {code}");
                                }
                                return None;
                            }
                            Err(error) => {
                                eprintln!("snapshot: {error:#}");
                                return None;
                            }
                        }
                    }
                }
            }
        })
        .await
        .ok()
        .flatten()
    } else {
        eprintln!("snapshot: camera not on");
        None
    };
    app.snapshot_holds.fetch_sub(1, Ordering::AcqRel);
    app.sync_media().await;
    match jpeg {
        Some(jpeg) => {
            eprintln!(
                "snapshot: jpeg {}B in {}ms",
                jpeg.len(),
                started.elapsed().as_millis()
            );
            (StatusCode::OK, [(header::CONTENT_TYPE, "image/jpeg")], jpeg).into_response()
        }
        None => {
            eprintln!(
                "snapshot: timeout after {}ms",
                started.elapsed().as_millis()
            );
            json_error(StatusCode::SERVICE_UNAVAILABLE, "camera")
        }
    }
}

fn capture_seconds(query: Option<&str>) -> f32 {
    query
        .and_then(|q| {
            q.split('&').find_map(|pair| {
                let (k, v) = pair.split_once('=')?;
                (k == "seconds").then(|| v.parse().ok())?
            })
        })
        .unwrap_or(2.0f32)
        .clamp(0.2, 8.0)
}

async fn capture(State(app): State<Arc<App>>, uri: axum::http::Uri) -> Response {
    let seconds = capture_seconds(uri.query());
    let want = ((seconds * 50.0).round() as usize).max(1);
    app.capture_holds.fetch_add(1, Ordering::AcqRel);
    app.sync_media().await;
    let mut rx = app.device.subscribe_pcm();
    let collect = async {
        let mut bytes = Vec::with_capacity(want * PCM_BYTES);
        while bytes.len() / PCM_BYTES < want {
            match rx.recv().await {
                Ok(frame) => bytes.extend_from_slice(&frame),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        bytes
    };
    let collected = tokio::time::timeout(Duration::from_secs_f32(seconds + 2.0), collect).await;
    app.capture_holds.fetch_sub(1, Ordering::AcqRel);
    app.sync_media().await;
    match collected {
        Ok(bytes) if bytes.len() >= PCM_BYTES => {
            let samples = crate::pcm::samples_from_le(&bytes);
            let wav = crate::pcm::write_wav(&samples);
            no_store((StatusCode::OK, [(header::CONTENT_TYPE, "audio/wav")], wav).into_response())
        }
        _ => json_error(StatusCode::SERVICE_UNAVAILABLE, "audio"),
    }
}

#[derive(Deserialize)]
struct LookBody {
    yaw_deg: f32,
    pitch_deg: f32,
    speed: Option<u16>,
}

async fn look(State(app): State<Arc<App>>, Json(body): Json<LookBody>) -> Response {
    app.clear_drive().await;
    forward_pose(
        app.device
            .look(body.yaw_deg, body.pitch_deg, body.speed)
            .await,
    )
}

#[derive(Deserialize)]
struct DriveBody {
    yaw_vel: i16,
    pitch_deg: f32,
}

/// Yaw velocity plus an absolute pitch target. Pointer events can arrive per
/// frame, so at most one datagram is sent per [`DRIVE_INTERVAL`]; a release
/// (`yaw_vel == 0` after a non-zero drive) always goes through so the head
/// cannot keep turning after the pointer is up.
async fn drive(State(app): State<Arc<App>>, Json(body): Json<DriveBody>) -> Response {
    let now = Instant::now();
    let cmd = DriveCmd {
        yaw_vel: body.yaw_vel,
        pitch_deg: body.pitch_deg,
    };
    let mut gate = app.drive.lock().await;
    gate.pending = Some(cmd);
    let release = cmd.yaw_vel == 0 && gate.yaw_vel != 0;
    if !release
        && gate
            .last_sent
            .is_some_and(|at| now.duration_since(at) < DRIVE_INTERVAL)
    {
        return no_store(
            (
                StatusCode::ACCEPTED,
                Json(json!({ "ok": true, "coalesced": true })),
            )
                .into_response(),
        );
    }
    let cmd = gate.pending.take().expect("set above");
    gate.last_sent = Some(now);
    gate.yaw_vel = cmd.yaw_vel;
    drop(gate);
    forward_pose(app.device.drive(cmd.yaw_vel, cmd.pitch_deg).await)
}

async fn stop(State(app): State<Arc<App>>) -> Response {
    app.clear_drive().await;
    forward_pose(app.device.stop().await)
}

async fn home(State(app): State<Arc<App>>) -> Response {
    app.clear_drive().await;
    forward_pose(app.device.home().await)
}

#[derive(Deserialize)]
struct RgbBody {
    r: u8,
    g: u8,
    b: u8,
}

async fn rgb(State(app): State<Arc<App>>, Json(body): Json<RgbBody>) -> Response {
    match app.device.rgb(body.r, body.g, body.b).await {
        Ok(reply) => map_ok(reply, json!({ "r": body.r, "g": body.g, "b": body.b })),
        Err(_) => json_error(StatusCode::SERVICE_UNAVAILABLE, "device"),
    }
}

#[derive(Deserialize)]
struct PttBody {
    on: bool,
}

async fn ptt(State(app): State<Arc<App>>, Json(body): Json<PttBody>) -> Response {
    app.ptt.store(body.on, Ordering::Relaxed);
    app.sync_media().await;
    match app.device.ptt(body.on).await {
        Ok(reply) => map_ok(reply, json!({ "on": body.on })),
        Err(_) => json_error(StatusCode::SERVICE_UNAVAILABLE, "device"),
    }
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PlayKind {
    #[default]
    Sine,
    Chirp,
    Click,
}

#[derive(Deserialize)]
struct PlayBody {
    #[serde(default)]
    kind: PlayKind,
    #[serde(default = "default_play_hz")]
    hz: f64,
    #[serde(default = "default_play_end_hz")]
    end_hz: f64,
    #[serde(default = "default_play_seconds")]
    seconds: f32,
    #[serde(default = "default_play_amplitude")]
    amplitude: f64,
}

fn default_play_hz() -> f64 {
    1000.0
}
fn default_play_end_hz() -> f64 {
    4000.0
}
fn default_play_seconds() -> f32 {
    2.0
}
fn default_play_amplitude() -> f64 {
    0.2
}

static PLAYING: AtomicBool = AtomicBool::new(false);

async fn play(State(app): State<Arc<App>>, Json(body): Json<PlayBody>) -> Response {
    if PLAYING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return json_error(StatusCode::CONFLICT, "busy");
    }
    let result = play_inner(app, body).await;
    PLAYING.store(false, Ordering::Release);
    result
}

async fn play_inner(app: Arc<App>, body: PlayBody) -> Response {
    let seconds = body.seconds.clamp(0.2, 8.0);
    let hz = body.hz.clamp(20.0, 7_800.0);
    let end_hz = body.end_hz.clamp(20.0, 7_800.0);
    let amplitude = body.amplitude.clamp(0.0, 1.0);
    let frames = (seconds * 50.0).round() as usize;

    app.ptt.store(true, Ordering::Relaxed);
    app.sync_media().await;
    if app.device.ptt(true).await.is_err() {
        app.ptt.store(false, Ordering::Relaxed);
        app.sync_media().await;
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "device");
    }

    let mut ticker = tokio::time::interval(Duration::from_millis(20));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;

    let mut phase = 0.0;
    let mut t_sec = 0.0;
    let mut sample_index = 0u32;
    let mut samples = [0i16; crate::pcm::FRAME_SAMPLES];
    for _ in 0..frames {
        ticker.tick().await;
        match body.kind {
            PlayKind::Sine => crate::pcm::fill_sine(&mut samples, &mut phase, hz, amplitude),
            PlayKind::Chirp => crate::pcm::fill_chirp(
                &mut samples,
                &mut phase,
                &mut t_sec,
                hz,
                end_hz,
                seconds as f64,
                amplitude,
            ),
            PlayKind::Click => {
                crate::pcm::fill_click(&mut samples, &mut sample_index, 1_600, 16, amplitude)
            }
        }
        app.device
            .send_pcm_down(crate::pcm::frame_from_i16(&samples))
            .await;
    }

    let _ = app.device.ptt(false).await;
    app.ptt.store(false, Ordering::Relaxed);
    app.sync_media().await;
    no_store(
        Json(json!({
            "ok": true,
            "kind": match body.kind {
                PlayKind::Sine => "sine",
                PlayKind::Chirp => "chirp",
                PlayKind::Click => "click",
            },
            "hz": hz,
            "end_hz": end_hz,
            "seconds": seconds,
            "amplitude": amplitude,
            "frames": frames,
        }))
        .into_response(),
    )
}

#[derive(Deserialize)]
struct OfferBody {
    sdp: String,
    #[serde(rename = "type")]
    _kind: Option<String>,
}

async fn offer(State(app): State<Arc<App>>, Json(body): Json<OfferBody>) -> Response {
    match app
        .media
        .answer_offer(body.sdp, app.device.clone(), Arc::clone(&app.ptt))
        .await
    {
        Ok(sdp) => {
            app.sync_media().await;
            Json(json!({ "sdp": sdp, "type": "answer" })).into_response()
        }
        Err(error) => {
            eprintln!("webrtc offer: {error:#}");
            json_error(StatusCode::SERVICE_UNAVAILABLE, "webrtc")
        }
    }
}

fn forward_pose(result: anyhow::Result<Reply>) -> Response {
    match result {
        Ok(reply) => {
            // The device coalesced the command away; the next refresh carries
            // the same intent, so this is not an HTTP failure.
            if rate_limited(&reply) {
                return no_store(
                    (
                        StatusCode::ACCEPTED,
                        Json(json!({ "ok": true, "throttled": true })),
                    )
                        .into_response(),
                );
            }
            if let Some(code) = device_error(&reply) {
                json_error(StatusCode::INTERNAL_SERVER_ERROR, &code)
            } else {
                Json(pose_body(reply)).into_response()
            }
        }
        Err(_) => json_error(StatusCode::SERVICE_UNAVAILABLE, "device"),
    }
}

fn map_ok(reply: Reply, ok_body: Value) -> Response {
    if let Some(code) = device_error(&reply) {
        json_error(StatusCode::INTERNAL_SERVER_ERROR, &code)
    } else {
        Json(ok_body).into_response()
    }
}

fn json_error(status: StatusCode, code: &str) -> Response {
    no_store((status, Json(json!({ "error": code }))).into_response())
}

fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

pub async fn drive_watchdog(app: Arc<App>) {
    loop {
        tokio::time::sleep(DRIVE_INTERVAL).await;
        let now = Instant::now();
        let action = {
            let mut gate = app.drive.lock().await;
            if gate.yaw_vel != 0
                && gate
                    .last_sent
                    .is_some_and(|at| now.duration_since(at) > DRIVE_STALE)
            {
                gate.last_sent = None;
                gate.yaw_vel = 0;
                gate.pending = None;
                Some(None)
            } else if gate.pending.is_some()
                && !gate
                    .last_sent
                    .is_some_and(|at| now.duration_since(at) < DRIVE_INTERVAL)
            {
                let cmd = gate.pending.take().expect("checked above");
                gate.last_sent = Some(now);
                gate.yaw_vel = cmd.yaw_vel;
                Some(Some(cmd))
            } else {
                None
            }
        };
        match action {
            Some(Some(cmd)) => {
                let _ = app.device.drive(cmd.yaw_vel, cmd.pitch_deg).await;
            }
            Some(None) => {
                let _ = app.device.stop().await;
            }
            None => {}
        }
    }
}

pub async fn media_watchdog(app: Arc<App>) {
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
        app.sync_media().await;
    }
}
