//! UDP client for the firmware hop: one socket carries control and media.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use stackchan_proto::{
    self as proto, CmdKind, JpegAssembler, MediaHeader, MediaKind, Request, CONTROL_PORT,
    PCM_BYTES, UDP_MAX_PACKET,
};
use tokio::net::{lookup_host, UdpSocket};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};
use tokio::time::{interval_at, sleep_until, timeout, timeout_at, Instant};

const RESOLVE_TIMEOUT: Duration = Duration::from_secs(3);

/// Hello RTT budget; the hello datagram is resent every [`CONTROL_RETRY`].
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const HEALTH_STALE: Duration = Duration::from_secs(3);
/// No control datagram for this long ends the session.
const SILENCE_TIMEOUT: Duration = Duration::from_secs(5);
/// Unanswered control datagrams are resent at this interval.
const CONTROL_RETRY: Duration = Duration::from_millis(400);

#[derive(Clone)]
pub struct Device {
    inner: Arc<Inner>,
}

struct Inner {
    commands: mpsc::Sender<Pending>,
    jpeg: watch::Sender<Option<Vec<u8>>>,
    health: watch::Sender<Option<(Instant, Value)>>,
    pcm_up: broadcast::Sender<[u8; PCM_BYTES]>,
    pcm_down: mpsc::Sender<[u8; PCM_BYTES]>,
    target: Mutex<String>,
    udp_frames: AtomicU64,
    udp_drops: AtomicU64,
}

struct Pending {
    request: Request,
    reply: oneshot::Sender<Value>,
}

/// One in-flight command: its serialized body is replayed on retry.
struct PendingEntry {
    body: Vec<u8>,
    reply: oneshot::Sender<Value>,
    last_sent: Instant,
}

impl Device {
    pub fn spawn(host: String) -> Self {
        let (commands, command_rx) = mpsc::channel(16);
        let (jpeg, _) = watch::channel(None);
        let (health, _) = watch::channel(None);
        let (pcm_up, _) = broadcast::channel(32);
        let (pcm_down, pcm_down_rx) = mpsc::channel(8);
        let inner = Arc::new(Inner {
            commands,
            jpeg,
            health,
            pcm_up,
            pcm_down,
            target: Mutex::new(String::new()),
            udp_frames: AtomicU64::new(0),
            udp_drops: AtomicU64::new(0),
        });
        tokio::spawn(supervisor(inner.clone(), host, command_rx, pcm_down_rx));
        Self { inner }
    }

    pub fn subscribe_jpeg(&self) -> watch::Receiver<Option<Vec<u8>>> {
        self.inner.jpeg.subscribe()
    }

    pub fn snapshot_jpeg(&self) -> Option<Vec<u8>> {
        self.inner.jpeg.borrow().clone()
    }

    pub fn health(&self) -> Option<Value> {
        match &*self.inner.health.borrow() {
            Some((at, value)) if at.elapsed() <= HEALTH_STALE => Some(value.clone()),
            _ => None,
        }
    }

    pub fn subscribe_pcm(&self) -> broadcast::Receiver<[u8; PCM_BYTES]> {
        self.inner.pcm_up.subscribe()
    }

    pub async fn send_pcm_down(&self, pcm: [u8; PCM_BYTES]) {
        let _ = self.inner.pcm_down.try_send(pcm);
    }

    pub fn target(&self) -> String {
        self.inner
            .target
            .try_lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub fn udp_stats(&self) -> (u64, u64) {
        (
            self.inner.udp_frames.load(Ordering::Relaxed),
            self.inner.udp_drops.load(Ordering::Relaxed),
        )
    }

    pub async fn command(&self, mut request: Request) -> Result<Value> {
        request.id = 0;
        let (tx, rx) = oneshot::channel();
        self.inner
            .commands
            .send(Pending { request, reply: tx })
            .await
            .map_err(|_| anyhow!("device link down"))?;
        timeout(Duration::from_secs(3), rx)
            .await
            .map_err(|_| anyhow!("device command timed out"))?
            .map_err(|_| anyhow!("device command dropped"))
    }
    pub async fn look(&self, yaw_deg: f32, pitch_deg: f32, speed: Option<u16>) -> Result<Value> {
        self.command(Request {
            yaw_deg: Some(yaw_deg),
            pitch_deg: Some(pitch_deg),
            speed,
            ..Request::new(CmdKind::Look)
        })
        .await
    }

    pub async fn spin(&self, yaw_vel: i16) -> Result<Value> {
        self.command(Request {
            yaw_vel: Some(yaw_vel),
            ..Request::new(CmdKind::Spin)
        })
        .await
    }

    pub async fn stop(&self) -> Result<Value> {
        self.simple(CmdKind::Stop).await
    }

    pub async fn home(&self) -> Result<Value> {
        self.simple(CmdKind::Home).await
    }

    pub async fn rgb(&self, r: u8, g: u8, b: u8) -> Result<Value> {
        self.command(Request {
            r: Some(r),
            g: Some(g),
            b: Some(b),
            ..Request::new(CmdKind::Rgb)
        })
        .await
    }

    pub async fn ptt(&self, on: bool) -> Result<Value> {
        self.command(Request {
            on: Some(on),
            ..Request::new(CmdKind::Ptt)
        })
        .await
    }

    pub async fn media(&self, camera: bool, audio: bool) -> Result<Value> {
        self.command(Request {
            camera: Some(camera),
            audio: Some(audio),
            ..Request::new(CmdKind::Media)
        })
        .await
    }

    pub fn clear_jpeg(&self) {
        let _ = self.inner.jpeg.send_replace(None);
    }

    async fn simple(&self, cmd: CmdKind) -> Result<Value> {
        self.command(Request::new(cmd)).await
    }
}

async fn supervisor(
    inner: Arc<Inner>,
    host: String,
    mut commands: mpsc::Receiver<Pending>,
    mut pcm_down: mpsc::Receiver<[u8; PCM_BYTES]>,
) {
    loop {
        match session(&inner, &host, &mut commands, &mut pcm_down).await {
            Ok(()) => eprintln!("device: session closed"),
            Err(error) => eprintln!("device: {error:#}"),
        }
        let _ = inner.jpeg.send_replace(None);
        let _ = inner.health.send_replace(None);
        inner.target.lock().await.clear();
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn session(
    inner: &Inner,
    host: &str,
    commands: &mut mpsc::Receiver<Pending>,
    pcm_down: &mut mpsc::Receiver<[u8; PCM_BYTES]>,
) -> Result<()> {
    let addr = resolve(host).await?;
    let udp = UdpSocket::bind("0.0.0.0:0").await.context("udp bind")?;
    {
        let mut target = inner.target.lock().await;
        *target = addr.to_string();
    }
    eprintln!("device: session {addr}");

    let mut udp_buf = [0u8; UDP_MAX_PACKET];
    let reply = hello(&udp, addr, &mut udp_buf).await?;
    // The hello reply is a full health body: publish it so `/v1/health` is
    // fresh immediately instead of waiting for the next 1 Hz event.
    if reply.get("uptime_ms").is_some() {
        let _ = inner.health.send_replace(Some((Instant::now(), reply)));
    }
    drive_session(inner, addr, commands, pcm_down, &udp, &mut udp_buf).await
}

async fn resolve(host: &str) -> Result<SocketAddr> {
    let addrs: Vec<SocketAddr> = timeout(RESOLVE_TIMEOUT, lookup_host((host, CONTROL_PORT)))
        .await
        .map_err(|_| anyhow!("resolve {host} timed out"))?
        .with_context(|| format!("resolve {host}"))?
        .collect();
    let addr = addrs
        .iter()
        .find(|addr| addr.is_ipv4())
        .or_else(|| addrs.first())
        .ok_or_else(|| anyhow!("no addresses for {host}"))?;
    Ok(*addr)
}

/// Send `hello` and wait for its reply, resending every [`CONTROL_RETRY`].
async fn hello(
    udp: &UdpSocket,
    addr: SocketAddr,
    udp_buf: &mut [u8; UDP_MAX_PACKET],
) -> Result<Value> {
    const HELLO_ID: u32 = 1;
    let request = Request {
        id: HELLO_ID,
        ..Request::new(CmdKind::Hello)
    };
    let body = serde_json::to_vec(&request)?;
    let deadline = Instant::now() + CONNECT_TIMEOUT;

    loop {
        send_body(udp, addr, &body).await?;
        let resend_at = Instant::now() + CONTROL_RETRY;
        loop {
            let wait_until = resend_at.min(deadline);
            let (len, from) = match timeout_at(wait_until, udp.recv_from(udp_buf)).await {
                Err(_) => {
                    if Instant::now() >= deadline {
                        return Err(anyhow!("hello {addr} timed out"));
                    }
                    break;
                }
                Ok(Err(error)) => return Err(error).context("udp recv"),
                Ok(Ok((len, from))) => (len, from),
            };
            if from != addr {
                continue;
            }
            let Some(value) = control_value(&udp_buf[..len]) else {
                continue;
            };
            if value.get("id").and_then(Value::as_u64) == Some(HELLO_ID as u64) {
                return Ok(value);
            }
        }
    }
}

async fn drive_session(
    inner: &Inner,
    addr: SocketAddr,
    commands: &mut mpsc::Receiver<Pending>,
    pcm_down: &mut mpsc::Receiver<[u8; PCM_BYTES]>,
    udp: &UdpSocket,
    udp_buf: &mut [u8; UDP_MAX_PACKET],
) -> Result<()> {
    let mut pending: HashMap<u32, PendingEntry> = HashMap::new();
    let mut assembler = JpegAssembler::new();
    let mut pcm_seq = 0u16;
    let mut keepalive = interval_at(
        Instant::now() + Duration::from_secs(4),
        Duration::from_secs(4),
    );
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut retry = interval_at(Instant::now() + CONTROL_RETRY, CONTROL_RETRY);
    retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut datagram = [0u8; UDP_MAX_PACKET];
    let mut next_id = HELLO_ID_NEXT;
    let mut last_rx = Instant::now();

    loop {
        tokio::select! {
            result = udp.recv_from(udp_buf) => {
                let (len, _) = result.context("udp recv")?;
                if let Some(value) = handle_udp(inner, &mut assembler, &udp_buf[..len]) {
                    last_rx = Instant::now();
                    ingest_json(inner, &mut pending, value);
                }
            }
            Some(pending_cmd) = commands.recv() => {
                let mut request = pending_cmd.request;
                if request.id == 0 {
                    request.id = next_id;
                    next_id = next_id.wrapping_add(1).max(HELLO_ID_NEXT);
                }
                let body = serde_json::to_vec(&request)?;
                send_body(udp, addr, &body).await?;
                pending.insert(
                    request.id,
                    PendingEntry {
                        body,
                        reply: pending_cmd.reply,
                        last_sent: Instant::now(),
                    },
                );
            }
            Some(pcm) = pcm_down.recv() => {
                if let Some(len) = proto::write_pcm(MediaKind::PcmDown, pcm_seq, &pcm, &mut datagram) {
                    match udp.try_send_to(&datagram[..len], addr) {
                        Ok(_) => pcm_seq = pcm_seq.wrapping_add(1),
                        Err(_) => {
                            inner.udp_drops.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
            _ = keepalive.tick() => {
                let request = Request {
                    id: next_id,
                    ..Request::new(CmdKind::Health)
                };
                next_id = next_id.wrapping_add(1).max(HELLO_ID_NEXT);
                let body = serde_json::to_vec(&request)?;
                // Fire and forget: a lost health tick only ages `health()`.
                let _ = send_body(udp, addr, &body).await;
            }
            _ = retry.tick() => {
                let now = Instant::now();
                pending.retain(|_, entry| !entry.reply.is_closed());
                for entry in pending.values_mut() {
                    if now.duration_since(entry.last_sent) >= CONTROL_RETRY {
                        let _ = send_body(udp, addr, &entry.body).await;
                        entry.last_sent = now;
                    }
                }
            }
            _ = sleep_until(last_rx + SILENCE_TIMEOUT) => {
                return Err(anyhow!("device silent"));
            }
        }
    }
}

/// `hello` owns id 1 per session; commands start above it.
const HELLO_ID_NEXT: u32 = 2;

async fn send_body(udp: &UdpSocket, addr: SocketAddr, body: &[u8]) -> Result<()> {
    let mut datagram = [0u8; UDP_MAX_PACKET];
    let len = proto::write_control(body, &mut datagram)
        .ok_or_else(|| anyhow!("control body too large"))?;
    udp.send_to(&datagram[..len], addr)
        .await
        .context("udp send")?;
    Ok(())
}

fn control_value(packet: &[u8]) -> Option<Value> {
    let (header, payload) = MediaHeader::parse(packet)?;
    if header.kind != MediaKind::Control {
        return None;
    }
    serde_json::from_slice(payload).ok()
}

/// Route one datagram. Returns the control JSON when it carried any; media is
/// handed to the JPEG/PCM watchers and never refreshes the silence timer.
fn handle_udp(inner: &Inner, assembler: &mut JpegAssembler, packet: &[u8]) -> Option<Value> {
    let Some((header, payload)) = MediaHeader::parse(packet) else {
        inner.udp_drops.fetch_add(1, Ordering::Relaxed);
        return None;
    };
    match header.kind {
        MediaKind::Control => serde_json::from_slice(payload).ok(),
        MediaKind::Jpeg => {
            if let Some(frame) = assembler.push(header, payload) {
                inner.udp_frames.fetch_add(1, Ordering::Relaxed);
                let _ = inner.jpeg.send_replace(Some(frame));
            }
            None
        }
        MediaKind::PcmUp => {
            let mut pcm = [0u8; PCM_BYTES];
            pcm.copy_from_slice(payload);
            let _ = inner.pcm_up.send(pcm);
            None
        }
        MediaKind::PcmDown => None,
    }
}

fn ingest_json(inner: &Inner, pending: &mut HashMap<u32, PendingEntry>, value: Value) {
    if value.get("ev").and_then(Value::as_str) == Some("health") {
        let _ = inner.health.send_replace(Some((Instant::now(), value)));
        return;
    }
    if let Some(id) = value.get("id").and_then(Value::as_u64) {
        if value.get("uptime_ms").is_some() {
            let _ = inner
                .health
                .send_replace(Some((Instant::now(), value.clone())));
        }
        if let Some(entry) = pending.remove(&(id as u32)) {
            let _ = entry.reply.send(value);
        }
    }
}

pub fn device_error(reply: &Value) -> Option<String> {
    if reply.get("ok").and_then(Value::as_bool) == Some(false) {
        Some(
            reply
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("device")
                .to_string(),
        )
    } else {
        None
    }
}

pub fn pose_body(reply: Value) -> Value {
    reply.get("pose").cloned().unwrap_or(json!({}))
}
