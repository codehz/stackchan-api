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
use heapless::String;
use picoserve::extract::{FromRequestParts, Json};
use picoserve::request::RequestParts;
use picoserve::response::chunked::{ChunkWriter, ChunkedResponse, Chunks, ChunksWritten};
use picoserve::response::{ContentBody, ContentHeaders, Response, StatusCode};
use picoserve::routing::{get, post, put};

use crate::camera;
use crate::lock::{self, LockError};
use crate::motion::{self, Pose};
use crate::hud;

type Body = String<512>;
type JsonResponse = Response<ContentHeaders, ContentBody<Body>>;
type ImageResponse = Response<ContentHeaders, ContentBody<alloc::vec::Vec<u8>>>;
const MJPEG_BOUNDARY: &str = "frame";

static CONFIG: picoserve::Config = picoserve::Config::const_default().keep_connection_alive();

/// Spawns three HTTP listeners sharing port 80. Each listener owns its
/// sockets and buffers; while one connection is served the others keep
/// accepting, so a single client cannot close the door on the rest.
pub fn spawn(spawner: &embassy_executor::Spawner, stack: Stack<'static>) {
    for _ in 0..6 {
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

#[embassy_executor::task(pool_size = 6)]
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
}

async fn index() -> &'static str {
    VIEWER_HTML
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
        ",\"lock\":{{\"held\":{},\"expires_in_ms\":{}}},\"camera\":\"{}\",\"audio\":{{\"uplink\":false,\"ptt\":false}}}}",
        lock_status.held,
        lock_status.expires_in_ms,
        if status.camera_ok == Some(true) { "ok" } else { "fail" },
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

const VIEWER_HTML: &str = r#"<!doctype html>
<html lang="zh">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>stackchan</title>
<body style="font-family: system-ui, sans-serif; margin: 2rem; background: #111; color: #eee">
<h1>stackchan</h1>
<p>远程摄像头与对讲查看器将在后续阶段接入。当前可用的接口：</p>
<ul>
<li><code>GET /v1/health</code></li>
<li><code>POST /v1/lock</code> · <code>POST /v1/lock/heartbeat</code> · <code>DELETE /v1/lock</code></li>
<li><code>POST /v1/motion/look</code> · <code>spin</code> · <code>stop</code> · <code>home</code></li>
</ul>
<h2>health</h2>
<pre id="health">loading…</pre>
<script>
setInterval(async () => {
  try {
    const response = await fetch('/v1/health');
    document.getElementById('health').textContent =
      JSON.stringify(await response.json(), null, 2);
  } catch (error) {
    document.getElementById('health').textContent = String(error);
  }
}, 1000);
</script>
</body>
</html>
"#;
