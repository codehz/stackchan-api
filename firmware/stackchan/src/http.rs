//! HTTP API (`/v1/...`) and the placeholder viewer page.
//!
//! The API is the scripting ABI: handlers translate requests into the same
//! motion/lock functions the serial CLI uses. Transport is plain HTTP on
//! port 80; the firmware only starts listening once DHCP has an address.

use alloc::boxed::Box;
use core::convert::Infallible;
use core::fmt::Write as _;
use core::future::Future;
use core::pin::Pin;

use embassy_net::Stack;
use embassy_time::Instant;
use esp_println::println;
use embassy_sync::pubsub::WaitResult;
use heapless::String;
use picoserve::extract::{FromRequestParts, Json};
use picoserve::request::RequestParts;
use picoserve::io::{Read, Write};
use picoserve::response::chunked::{ChunkWriter, ChunkedResponse, Chunks, ChunksWritten};
use picoserve::response::ws::{self, Message, WebSocketCallback};
use picoserve::response::{ContentBody, ContentHeaders, Response, StatusCode};
use picoserve::routing::{get, post, put};

use crate::audio;
use crate::camera;
use crate::lock::{self, LockError};
use crate::motion::{self, Pose};
use crate::hud;

type Body = String<512>;
type JsonResponse = Response<ContentHeaders, ContentBody<Body>>;
type ImageResponse = Response<ContentHeaders, ContentBody<alloc::vec::Vec<u8>>>;
const MJPEG_BOUNDARY: &str = "frame";

const TIMEOUTS: picoserve::Timeouts = picoserve::Timeouts {
    start_read_request: embassy_time::Duration::from_secs(5),
    persistent_start_read_request: embassy_time::Duration::from_secs(2),
    read_request: embassy_time::Duration::from_secs(5),
    // Slow Wi-Fi retransmissions must not abort a stream mid-frame.
    write: embassy_time::Duration::from_secs(10),
};

// Close after each response: a listener tier that waits for a second request
// on a kept-alive socket is a socket a new client cannot use. LAN handshakes
// are cheap; camera streams and audio WS are unaffected.
static CONFIG: picoserve::Config = picoserve::Config::new(TIMEOUTS);

/// Spawns eight HTTP listeners sharing port 80. Each listener owns its
/// sockets and buffers; while one connection is served the others keep
/// accepting, so a single client cannot close the door on the rest.
pub fn spawn(spawner: &embassy_executor::Spawner, stack: Stack<'static>) {
    for _ in 0..8 {
        let http_buffer = alloc::boxed::Box::leak(
            alloc::vec![0u8; 2048].into_boxed_slice(),
        );
        let tcp_rx = alloc::boxed::Box::leak(
            alloc::vec![0u8; 2048].into_boxed_slice(),
        );
        let tcp_tx = alloc::boxed::Box::leak(
            alloc::vec![0u8; 2048].into_boxed_slice(),
        );

        // Boxing the server future keeps its (large, handler-dependent)
        // type out of the embassy task layout.
        let server = SendFuture(Box::pin(async move {
            stack.wait_config_up().await;
            let app = routes();
            loop {
                picoserve::Server::new(&app, &CONFIG, http_buffer)
                    .listen_and_serve("http", stack, 80, tcp_rx, tcp_tx)
                    .await;
            }
        }));
        spawner.spawn(http_runner(server).unwrap());
    }
}

/// picoserve keeps `Cell`/`NonNull` state in its future. The HTTP server is
/// only ever polled by the core-0 executor task that owns it, never migrated
/// or polled concurrently, so asserting `Send` is sound for this usage.
struct SendFuture(Pin<Box<dyn Future<Output = ()>>>);

// SAFETY: see the type comment; the future is polled from one executor only.
unsafe impl Send for SendFuture {}

#[embassy_executor::task(pool_size = 8)]
async fn http_runner(server: SendFuture) {
    server.0.await;
}

fn routes() -> picoserve::Router<impl picoserve::routing::PathRouter> {
    picoserve::Router::new()
        .route("/", get(index))
        .route("/v1/health", get(health))
        .route("/v1/lock", post(acquire_lock).delete(release_lock))
        .route("/v1/lock/heartbeat", post(heartbeat))
        .route("/v1/motion/look", post(look))
        .route("/v1/motion/spin", post(spin))
        .route("/v1/motion/stop", post(stop))
        .route("/v1/motion/home", post(home))
        .route("/v1/camera/snapshot", get(camera_snapshot))
        .route("/v1/camera/stream", get(camera_stream))
        .route("/v1/rgb", put(rgb))
        .route("/v1/audio/ws", get(audio_ws))
}

async fn index() -> Response<ContentHeaders, ContentBody<&'static str>> {
    Response::ok(VIEWER_HTML).with_content_type("text/html; charset=utf-8")
}

async fn audio_ws(
    token: LockToken,
    upgrade: ws::WebSocketUpgrade,
) -> impl picoserve::response::IntoResponse {
    upgrade.on_upgrade(AudioSocket {
        token: token.to_array(),
    })
}

struct AudioSocket {
    /// `X-Lock` supplied at the upgrade, usable for PTT frames without a lock
    /// field.
    token: Option<[u8; 16]>,
}

impl WebSocketCallback for AudioSocket {
    async fn run<R: Read, W: Write<Error = R::Error>>(
        self,
        mut rx: ws::SocketRx<R>,
        mut tx: ws::SocketTx<W>,
    ) -> Result<(), W::Error> {
        let Some(mut subscriber) = audio::subscribe() else {
            let _ = tx.send_text("{\"type\":\"error\",\"error\":\"busy\"}").await;
            return tx.close(None).await;
        };

        let mut buffer = [0u8; 768];
        let mut ptt = false;
        let mut token = self.token;

        loop {
            let message = match rx
                .next_message(&mut buffer, subscriber.next_message())
                .await?
            {
                picoserve::futures::Either::First(Ok(message)) => message,
                picoserve::futures::Either::First(Err(_)) => break,
                picoserve::futures::Either::Second(WaitResult::Message(chunk)) => {
                    tx.send_binary(&chunk).await?;
                    continue;
                }
                picoserve::futures::Either::Second(WaitResult::Lagged(_)) => continue,
            };

            match message {
                Message::Text(text) => {
                    handle_audio_text(text, &mut ptt, &mut token, &mut tx).await?;
                }
                Message::Binary(bytes) => {
                    if ptt
                        && token.is_some_and(|id| {
                            core::str::from_utf8(&id)
                                .is_ok_and(|id| lock::check(Some(id)).is_ok())
                        })
                    {
                        audio::send_downlink(bytes);
                    }
                }
                Message::Ping(ping) => tx.send_pong(ping).await?,
                Message::Pong(_) => {}
                Message::Close(_) => break,
            }
        }

        if ptt {
            audio::ptt_end();
        }
        tx.close(None).await
    }
}

async fn handle_audio_text<W: Write>(
    text: &str,
    ptt: &mut bool,
    token: &mut Option<[u8; 16]>,
    tx: &mut ws::SocketTx<W>,
) -> Result<(), W::Error> {
    if !text.contains("\"ptt\"") {
        return Ok(());
    }
    let on = text.contains("\"on\":true");
    if on {
        let Some(id) = extract_lock(text).or(*token) else {
            tx.send_text("{\"type\":\"error\",\"error\":\"lock_required\"}")
                .await?;
            return Ok(());
        };
        let id_text = core::str::from_utf8(&id).unwrap_or("");
        if lock::check(Some(id_text)).is_err() {
            tx.send_text("{\"type\":\"error\",\"error\":\"lock_required\"}")
                .await?;
            return Ok(());
        }
        *token = Some(id);
        if !*ptt {
            *ptt = true;
            audio::ptt_begin();
        }
    } else if *ptt {
        *ptt = false;
        audio::ptt_end();
    }
    Ok(())
}

fn extract_lock(text: &str) -> Option<[u8; 16]> {
    let marker = "\"lock\":\"";
    let start = text.find(marker)? + marker.len();
    let bytes = text.as_bytes();
    if start + 16 > bytes.len() || bytes[start + 16] != b'"' {
        return None;
    }
    let mut token = [0u8; 16];
    for (slot, byte) in token.iter_mut().zip(&bytes[start..start + 16]) {
        if !byte.is_ascii_hexdigit() {
            return None;
        }
        *slot = *byte;
    }
    Some(token)
}

async fn camera_snapshot() -> ImageResponse {
    match camera::latest() {
        Some((_, jpeg)) => Response::ok(jpeg).with_content_type("image/jpeg"),
        None => Response::ok(alloc::vec::Vec::new())
            .with_content_type("image/jpeg")
            .with_status_code(StatusCode::SERVICE_UNAVAILABLE),
    }
}

async fn camera_stream() -> ChunkedResponse<CameraChunks> {
    ChunkedResponse::new(CameraChunks)
}

struct CameraChunks;

impl Chunks for CameraChunks {
    fn content_type(&self) -> &'static str {
        "multipart/x-mixed-replace; boundary=frame"
    }

    async fn write_chunks<W: picoserve::io::Write>(
        self,
        mut writer: ChunkWriter<W>,
    ) -> Result<ChunksWritten, W::Error> {
        let mut last_sequence = 0u32;
        loop {
            if let Some((sequence, jpeg)) = camera::latest()
                && sequence != last_sequence
            {
                last_sequence = sequence;
                write!(
                    &mut writer,
                    "--{MJPEG_BOUNDARY}\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                    jpeg.len()
                )
                .await?;
                writer.write_chunk(&jpeg).await?;
                writer.write_chunk(b"\r\n").await?;
            }
            embassy_time::Timer::after(embassy_time::Duration::from_millis(50)).await;
        }
    }
}

#[derive(serde::Deserialize)]
struct LookRequest {
    yaw_deg: f32,
    pitch_deg: f32,
    speed: Option<u16>,
}

#[derive(serde::Deserialize)]
struct RgbRequest {
    r: u8,
    g: u8,
    b: u8,
}

#[derive(serde::Deserialize)]
struct SpinRequest {
    yaw_vel: i16,
}

/// `X-Lock` request header, copied out so handler functions stay lifetime-free.
struct LockToken {
    bytes: [u8; 16],
    len: usize,
}

impl LockToken {
    fn to_array(&self) -> Option<[u8; 16]> {
        if self.len == 16 {
            Some(self.bytes)
        } else {
            None
        }
    }

    fn as_str(&self) -> Option<&str> {
        if self.len == 0 {
            return None;
        }
        core::str::from_utf8(&self.bytes[..self.len]).ok()
    }
}

impl<'r, State> FromRequestParts<'r, State> for LockToken {
    type Rejection = Infallible;

    async fn from_request_parts(
        _state: &'r State,
        parts: &RequestParts<'r>,
    ) -> Result<Self, Self::Rejection> {
        let Some(value) = parts.headers().get("x-lock") else {
            return Ok(Self {
                bytes: [0; 16],
                len: 0,
            });
        };
        let raw = value.as_raw();
        let mut bytes = [0u8; 16];
        if raw.len() > bytes.len() {
            return Ok(Self { bytes, len: 0 });
        }
        bytes[..raw.len()].copy_from_slice(raw);
        Ok(Self {
            bytes,
            len: raw.len(),
        })
    }
}

async fn health() -> JsonResponse {
    let status = hud::snapshot();
    let lock_status = lock::status();
    let uptime = Instant::now().as_millis();

    let mut body = Body::new();
    let _ = write!(&mut body, "{{\"uptime_ms\":{uptime},\"wifi\":{{");

    match status.ssid {
        Some(ssid) => {
            let _ = write!(&mut body, "\"ssid\":");
            write_json_string(&mut body, ssid.as_str());
        }
        None => {
            let _ = write!(&mut body, "\"ssid\":null");
        }
    }
    let _ = write!(&mut body, ",\"ip\":");
    match status.ip {
        Some(ip) => {
            let _ = write!(&mut body, "\"{ip}\"");
        }
        None => {
            let _ = write!(&mut body, "null");
        }
    }
    let _ = write!(&mut body, ",\"rssi\":");
    match status.rssi {
        Some(rssi) => {
            let _ = write!(&mut body, "{rssi}");
        }
        None => {
            let _ = write!(&mut body, "null");
        }
    }
    let _ = write!(&mut body, "}},\"battery_mv\":");
    match status.battery_mv {
        Some(millivolts) => {
            let _ = write!(&mut body, "{millivolts}");
        }
        None => {
            let _ = write!(&mut body, "null");
        }
    }

    let _ = write!(&mut body, ",\"pose\":");
    match (status.yaw_deg, status.pitch_deg) {
        (Some(yaw), Some(pitch)) => {
            let _ = write!(
                &mut body,
                "{{\"yaw_deg\":{yaw:.1},\"pitch_deg\":{pitch:.1},\"spinning\":{}}}",
                status.spinning
            );
        }
        _ => {
            let _ = write!(&mut body, "null");
        }
    }

    let _ = write!(
        &mut body,
        ",\"lock\":{{\"held\":{},\"expires_in_ms\":{}}},\"camera\":\"{}\",\"audio\":{{\"uplink\":{},\"ptt\":{}}}}}",
        lock_status.held,
        lock_status.expires_in_ms,
        if status.camera_ok == Some(true) { "ok" } else { "fail" },
        audio::ready(),
        audio::ptt_active(),
    );
    json(StatusCode::OK, body)
}

async fn acquire_lock() -> JsonResponse {
    match lock::acquire() {
        Ok(token) => {
            let mut body = Body::new();
            let _ = write!(
                &mut body,
                "{{\"id\":\"{}\",\"ttl_ms\":{}}}",
                core::str::from_utf8(&token).unwrap_or("?"),
                lock::TTL_MS
            );
            json(StatusCode::OK, body)
        }
        Err(LockError::Locked) => error(StatusCode::LOCKED, "locked"),
        Err(LockError::Required) => error(StatusCode::CONFLICT, "lock_required"),
    }
}

async fn heartbeat(token: LockToken) -> JsonResponse {
    match lock::heartbeat(token.as_str()) {
        Ok(()) => {
            let mut body = Body::new();
            let _ = write!(&mut body, "{{\"ttl_ms\":{}}}", lock::TTL_MS);
            json(StatusCode::OK, body)
        }
        Err(error) => lock_error(error),
    }
}

async fn release_lock(token: LockToken) -> JsonResponse {
    if lock::release(token.as_str()) {
        audio::force_ptt_off();
        if let Err(error) = motion::stop().await {
            println!("http: stop after release failed: {error:?}");
        }
        let mut body = Body::new();
        let _ = write!(&mut body, "{{\"released\":true}}");
        json(StatusCode::OK, body)
    } else {
        error(StatusCode::CONFLICT, "lock_required")
    }
}

async fn look(token: LockToken, Json(request): Json<LookRequest>) -> JsonResponse {
    if let Err(error) = lock::check(token.as_str()) {
        return lock_error(error);
    }
    match motion::look(
        request.yaw_deg,
        request.pitch_deg,
        request.speed.unwrap_or(500),
    )
    .await
    {
        Ok(pose) => pose_json(pose),
        Err(error) => motion_error(error),
    }
}

async fn spin(token: LockToken, Json(request): Json<SpinRequest>) -> JsonResponse {
    if let Err(error) = lock::check(token.as_str()) {
        return lock_error(error);
    }
    match motion::spin(request.yaw_vel).await {
        Ok(()) => {
            let mut body = Body::new();
            let _ = write!(&mut body, "{{\"spinning\":true}}");
            json(StatusCode::OK, body)
        }
        Err(error) => motion_error(error),
    }
}

async fn rgb(Json(request): Json<RgbRequest>) -> JsonResponse {
    match crate::bsp::i2c::set_rgb(request.r, request.g, request.b).await {
        Ok(()) => {
            let mut body = Body::new();
            let _ = write!(
                &mut body,
                "{{\"r\":{},\"g\":{},\"b\":{}}}",
                request.r, request.g, request.b
            );
            json(StatusCode::OK, body)
        }
        Err(rgb_error) => {
            println!("http: rgb failed: {rgb_error:?}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "rgb")
        }
    }
}

async fn stop(token: LockToken) -> JsonResponse {
    if let Err(error) = lock::check(token.as_str()) {
        return lock_error(error);
    }
    match motion::stop().await {
        Ok(pose) => pose_json(pose),
        Err(error) => motion_error(error),
    }
}

async fn home(token: LockToken) -> JsonResponse {
    if let Err(error) = lock::check(token.as_str()) {
        return lock_error(error);
    }
    match motion::home().await {
        Ok(pose) => pose_json(pose),
        Err(error) => motion_error(error),
    }
}

fn pose_json(pose: Pose) -> JsonResponse {
    let mut body = Body::new();
    let _ = write!(
        &mut body,
        "{{\"yaw_deg\":{:.1},\"pitch_deg\":{:.1},\"spinning\":{}}}",
        pose.yaw_deg, pose.pitch_deg, pose.spinning
    );
    json(StatusCode::OK, body)
}

fn lock_error(lock_error: LockError) -> JsonResponse {
    match lock_error {
        LockError::Required => error(StatusCode::CONFLICT, "lock_required"),
        LockError::Locked => error(StatusCode::LOCKED, "locked"),
    }
}

fn motion_error(motion_error: motion::MotionError) -> JsonResponse {
    println!("http: motion error: {motion_error:?}");
    error(StatusCode::INTERNAL_SERVER_ERROR, "servo")
}

fn error(status: StatusCode, code: &str) -> JsonResponse {
    let mut body = Body::new();
    let _ = write!(&mut body, "{{\"error\":\"{code}\"}}");
    json(status, body)
}

fn json(status: StatusCode, body: Body) -> JsonResponse {
    Response::ok(body)
        .with_content_type("application/json")
        .with_status_code(status)
}

fn write_json_string(out: &mut Body, text: &str) {
    let _ = out.push('"');
    for character in text.chars() {
        match character {
            '"' => {
                let _ = out.push_str("\\\"");
            }
            '\\' => {
                let _ = out.push_str("\\\\");
            }
            control if (control as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", control as u32);
            }
            other => {
                let _ = out.push(other);
            }
        }
    }
    let _ = out.push('"');
}

const VIEWER_HTML: &str = r##"<!doctype html>
<html lang="zh">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>stackchan</title>
<style>
  body { margin: 0; background: #101014; color: #e8e8ee; font: 14px/1.4 system-ui, sans-serif; }
  main { display: flex; gap: 16px; padding: 16px; flex-wrap: wrap; }
  .view { flex: 1 1 640px; min-width: 320px; }
  .view img { width: 100%; image-rendering: auto; border-radius: 8px; background: #000; }
  .side { flex: 0 0 300px; display: flex; flex-direction: column; gap: 12px; }
  fieldset { border: 1px solid #333; border-radius: 8px; margin: 0; padding: 10px 12px; }
  legend { color: #9aa; }
  label { display: flex; align-items: center; gap: 8px; margin: 4px 0; }
  input[type=range] { flex: 1; }
  button { background: #26262e; color: #eee; border: 1px solid #3a3a44; border-radius: 8px; padding: 8px 12px; font: inherit; cursor: pointer; }
  button:active { background: #3a3a48; }
  button.ptt { background: #6d1f1f; }
  button.ptt.on { background: #a52626; }
  .row { display: flex; gap: 8px; flex-wrap: wrap; }
  #lock { font-variant-numeric: tabular-nums; }
  #health { margin: 0; white-space: pre-wrap; color: #aab; font-size: 12px; }
  .muted { color: #778; }
</style>
<main>
  <div class="view">
    <img id="stream" src="/v1/camera/stream" alt="stackchan camera">
  </div>
  <div class="side">
    <fieldset><legend>控制锁</legend>
      <div>状态：<span id="lock">未持有</span></div>
      <div class="row" style="margin-top:6px">
        <button id="lockBtn">取得控制锁</button>
        <button id="releaseBtn">释放</button>
      </div>
    </fieldset>
    <fieldset><legend>姿态</legend>
      <label>偏航 <input id="yaw" type="range" min="-128" max="128" step="1" value="0"><span id="yawv">0</span></label>
      <label>俯仰 <input id="pitch" type="range" min="5" max="85" step="1" value="45"><span id="pitchv">45</span></label>
      <div class="row">
        <button id="look">转到</button>
        <button id="home">回中</button>
        <button id="stop">停止</button>
      </div>
      <div class="row">
        <button id="spinL">◀ 持续左转</button>
        <button id="spinR">持续右转 ▶</button>
      </div>
    </fieldset>
    <fieldset><legend>对讲</legend>
      <div class="row">
        <button id="ptt" class="ptt">按住说话</button>
      </div>
      <div class="muted" style="margin-top:6px">按住需要控制锁；松开即停止下行。浏览器只允许在 HTTPS 或 localhost 页面使用麦克风。</div>
    </fieldset>
    <fieldset><legend>灯环</legend>
      <div class="row">
        <input id="rgb" type="color" value="#00ff00">
        <button id="rgbApply">应用</button>
      </div>
    </fieldset>
    <fieldset><legend>health</legend>
      <pre id="health">loading…</pre>
    </fieldset>
  </div>
</main>
<script>
const $ = (id) => document.getElementById(id);
let lockId = null;
let lockTimer = null;
let ws = null;
let pttActive = false;
let playCtx = null;
let playTime = 0;
let micCtx = null;
let micNode = null;
let micPending = [];

function setLockText(text) { $('lock').textContent = text; }

function dropLock() {
  lockId = null;
  if (lockTimer) { clearInterval(lockTimer); lockTimer = null; }
  stopPtt();
  setLockText('未持有');
}

async function acquireLock() {
  if (lockId) return true;
  const response = await fetch('/v1/lock', { method: 'POST' });
  if (response.ok) {
    lockId = (await response.json()).id;
    setLockText('持有 ' + lockId);
    lockTimer = setInterval(heartbeat, 1000);
    return true;
  }
  setLockText(response.status === 423 ? '被其他客户端占用' : '获取失败 ' + response.status);
  return false;
}

async function heartbeat() {
  if (!lockId) return;
  try {
    const response = await fetch('/v1/lock/heartbeat', { method: 'POST', headers: { 'X-Lock': lockId } });
    if (!response.ok) dropLock();
  } catch (e) { /* keep trying */ }
}

async function api(path, options) {
  options = options || {};
  const headers = Object.assign({}, options.headers || {});
  if (lockId) headers['X-Lock'] = lockId;
  const response = await fetch(path, Object.assign({}, options, { headers }));
  if (response.status === 409 || response.status === 423) {
    setLockText(response.status === 423 ? '被其他客户端占用' : '锁已失效');
    dropLock();
  }
  return response;
}

window.addEventListener('beforeunload', () => {
  if (lockId) fetch('/v1/lock', { method: 'DELETE', headers: { 'X-Lock': lockId }, keepalive: true });
});

function bindRange(id, out) {
  $(id).addEventListener('input', () => { $(out).textContent = $(id).value; });
}
bindRange('yaw', 'yawv');
bindRange('pitch', 'pitchv');

$('lockBtn').onclick = async () => { await acquireLock(); };
$('releaseBtn').onclick = async () => {
  if (!lockId) return;
  await api('/v1/lock', { method: 'DELETE' });
  dropLock();
};

$('look').onclick = async () => {
  if (!await acquireLock()) return;
  await api('/v1/motion/look', {
    method: 'POST', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ yaw_deg: Number($('yaw').value), pitch_deg: Number($('pitch').value), speed: 500 })
  });
};
$('home').onclick = async () => { if (await acquireLock()) await api('/v1/motion/home', { method: 'POST' }); };
$('stop').onclick = async () => { if (await acquireLock()) await api('/v1/motion/stop', { method: 'POST' }); };

async function spin(velocity) {
  if (!await acquireLock()) return;
  await api('/v1/motion/spin', {
    method: 'POST', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ yaw_vel: velocity })
  });
}
async function stopSpin() {
  if (!lockId) return;
  await api('/v1/motion/stop', { method: 'POST' });
}
for (const [id, velocity] of [['spinL', -700], ['spinR', 700]]) {
  const button = $(id);
  button.addEventListener('pointerdown', (e) => { e.preventDefault(); button.setPointerCapture(e.pointerId); spin(velocity); });
  button.addEventListener('pointerup', stopSpin);
  button.addEventListener('pointercancel', stopSpin);
}

$('rgbApply').onclick = async () => {
  const hex = $('rgb').value;
  const r = parseInt(hex.slice(1, 3), 16), g = parseInt(hex.slice(3, 5), 16), b = parseInt(hex.slice(5, 7), 16);
  await fetch('/v1/rgb', {
    method: 'PUT', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ r, g, b })
  });
};

function wsSend(payload) {
  if (ws && ws.readyState === WebSocket.OPEN) ws.send(payload);
}

function connectAudio() {
  ws = new WebSocket((location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/v1/audio/ws');
  ws.binaryType = 'arraybuffer';
  ws.onmessage = (event) => {
    if (typeof event.data === 'string') {
      try { const message = JSON.parse(event.data); if (message.type === 'error') setLockText('对讲：' + message.error); } catch (e) {}
      return;
    }
    if (!pttActive) playPcm(event.data);
  };
  ws.onclose = () => setTimeout(connectAudio, 1000);
}

function playPcm(buffer) {
  if (!playCtx) playCtx = new AudioContext();
  if (playCtx.state === 'suspended') playCtx.resume();
  const samples = new Int16Array(buffer);
  if (!samples.length) return;
  const f32 = new Float32Array(samples.length);
  for (let i = 0; i < samples.length; i++) f32[i] = samples[i] / 32768;
  const audioBuffer = playCtx.createBuffer(1, f32.length, 16000);
  audioBuffer.copyToChannel(f32, 0);
  const source = playCtx.createBufferSource();
  source.buffer = audioBuffer;
  source.connect(playCtx.destination);
  const now = playCtx.currentTime;
  if (playTime < now + 0.02) playTime = now + 0.05;
  source.start(playTime);
  playTime += audioBuffer.duration;
}

async function startMic() {
  if (!micCtx) {
    micCtx = new AudioContext();
    const stream = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true } });
    const source = micCtx.createMediaStreamSource(stream);
    micNode = micCtx.createScriptProcessor(4096, 1, 1);
    const sink = micCtx.createGain();
    sink.gain.value = 0;
    source.connect(micNode);
    micNode.connect(sink);
    sink.connect(micCtx.destination);
    micNode.onaudioprocess = (event) => {
      if (!pttActive) return;
      const input = event.inputBuffer.getChannelData(0);
      const ratio = micCtx.sampleRate / 16000;
      let position = 0;
      while (position < input.length - 1) {
        const index = Math.floor(position);
        const fraction = position - index;
        const sample = input[index] * (1 - fraction) + input[index + 1] * fraction;
        micPending.push(sample);
        position += ratio;
      }
      while (micPending.length >= 320) {
        const pcm = new Int16Array(320);
        for (let i = 0; i < 320; i++) pcm[i] = Math.max(-1, Math.min(1, micPending[i])) * 32767;
        micPending = micPending.slice(320);
        wsSend(pcm.buffer);
      }
    };
  }
  if (micCtx.state === 'suspended') await micCtx.resume();
}

async function startPtt() {
  if (pttActive) return;
  if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
    setLockText('对讲需要 HTTPS 或 localhost（当前非安全上下文）');
    return;
  }
  if (!await acquireLock()) return;
  try {
    await startMic();
  } catch (error) {
    setLockText('麦克风不可用：' + error.message);
    return;
  }
  pttActive = true;
  $('ptt').classList.add('on');
  wsSend(JSON.stringify({ type: 'ptt', on: true, lock: lockId }));
}

function stopPtt() {
  if (!pttActive) return;
  pttActive = false;
  $('ptt').classList.remove('on');
  wsSend(JSON.stringify({ type: 'ptt', on: false, lock: lockId }));
}

const pttButton = $('ptt');
pttButton.addEventListener('pointerdown', (event) => { event.preventDefault(); pttButton.setPointerCapture(event.pointerId); startPtt(); });
pttButton.addEventListener('pointerup', stopPtt);
pttButton.addEventListener('pointercancel', stopPtt);
pttButton.addEventListener('pointerleave', stopPtt);

function showHealth(health) {
  const wifi = health.wifi || {};
  const pose = health.pose || {};
  const lock = health.lock || {};
  $('health').textContent =
    'ip       ' + (wifi.ip || 'none') + '\n' +
    'ssid     ' + (wifi.ssid || '-') + '  ' + (wifi.rssi ?? '-') + ' dBm\n' +
    'battery  ' + (health.battery_mv ?? '-') + ' mV\n' +
    'yaw/pitch ' + (pose.yaw_deg ?? '-') + ' / ' + (pose.pitch_deg ?? '-') + (pose.spinning ? ' SPIN' : '') + '\n' +
    'lock     ' + (lock.held ? (lock.expires_in_ms / 1000).toFixed(1) + ' s' : 'free') + '\n' +
    'camera   ' + health.camera + '\n' +
    'audio    uplink=' + health.audio.uplink + ' ptt=' + health.audio.ptt;
}

setInterval(async () => {
  try { showHealth(await (await fetch('/v1/health')).json()); } catch (e) {}
}, 1000);

connectAudio();
</script>
</html>
"##;
