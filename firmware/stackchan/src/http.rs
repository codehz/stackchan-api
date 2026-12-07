//! HTTP API (`/v1/...`) and the placeholder viewer page.
//!
//! The API is the scripting ABI: handlers translate requests into the same
//! motion/lock functions the serial CLI uses. Transport is plain HTTP on
//! port 80; the firmware only starts listening once DHCP has an address.

use core::convert::Infallible;
use core::fmt::Write as _;

use embassy_net::Stack;
use embassy_time::Instant;
use esp_println::println;
use heapless::String;
use picoserve::extract::{FromRequestParts, Json};
use picoserve::request::RequestParts;
use picoserve::response::{ContentBody, ContentHeaders, Response, StatusCode};
use picoserve::routing::{get, post};

use crate::lock::{self, LockError};
use crate::motion::{self, Pose};
use crate::hud;

type Body = String<512>;
type JsonResponse = Response<ContentHeaders, ContentBody<Body>>;

static CONFIG: picoserve::Config = picoserve::Config::const_default().keep_connection_alive();

#[embassy_executor::task(pool_size = 3)]
pub async fn http_task(stack: Stack<'static>) -> ! {
    stack.wait_config_up().await;
    let app = picoserve::Router::new()
        .route("/", get(index))
        .route("/v1/health", get(health))
        .route("/v1/lock", post(acquire_lock).delete(release_lock))
        .route("/v1/lock/heartbeat", post(heartbeat))
        .route("/v1/motion/look", post(look))
        .route("/v1/motion/spin", post(spin))
        .route("/v1/motion/stop", post(stop))
        .route("/v1/motion/home", post(home));

    let mut http_buffer = [0u8; 2048];
    let mut tcp_rx = [0u8; 2048];
    let mut tcp_tx = [0u8; 2048];
    loop {
        picoserve::Server::new(&app, &CONFIG, &mut http_buffer)
            .listen_and_serve("http", stack, 80, &mut tcp_rx, &mut tcp_tx)
            .await;
        println!("http: listener stopped, restarting");
    }
}

async fn index() -> &'static str {
    VIEWER_HTML
}

#[derive(serde::Deserialize)]
struct LookRequest {
    yaw_deg: f32,
    pitch_deg: f32,
    speed: Option<u16>,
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
