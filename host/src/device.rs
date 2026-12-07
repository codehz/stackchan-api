//! TCP/UDP client for the firmware hop.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use stackchan_proto::{
    self as proto, CmdKind, JpegAssembler, MediaHeader, MediaKind, Request, CONTROL_PORT,
    PCM_BYTES, TCP_MAX_FRAME, UDP_MAX_PACKET,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{lookup_host, TcpStream, UdpSocket};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};
use tokio::time::{interval_at, sleep_until, timeout, Instant};

const RESOLVE_TIMEOUT: Duration = Duration::from_secs(3);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const HEALTH_STALE: Duration = Duration::from_secs(3);
const SILENCE_TIMEOUT: Duration = Duration::from_secs(5);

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
            id: 0,
            cmd: CmdKind::Look,
            yaw_deg: Some(yaw_deg),
            pitch_deg: Some(pitch_deg),
            speed,
            udp_port: None,
            yaw_vel: None,
            r: None,
            g: None,
            b: None,
            on: None,
        })
        .await
    }

    pub async fn spin(&self, yaw_vel: i16) -> Result<Value> {
        self.command(Request {
            id: 0,
            cmd: CmdKind::Spin,
            yaw_vel: Some(yaw_vel),
            udp_port: None,
            yaw_deg: None,
            pitch_deg: None,
            speed: None,
            r: None,
            g: None,
            b: None,
            on: None,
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
            id: 0,
            cmd: CmdKind::Rgb,
            r: Some(r),
            g: Some(g),
            b: Some(b),
            udp_port: None,
            yaw_deg: None,
            pitch_deg: None,
            speed: None,
            yaw_vel: None,
            on: None,
        })
        .await
    }

    pub async fn ptt(&self, on: bool) -> Result<Value> {
        self.command(Request {
            id: 0,
            cmd: CmdKind::Ptt,
            on: Some(on),
            udp_port: None,
            yaw_deg: None,
            pitch_deg: None,
            speed: None,
            yaw_vel: None,
            r: None,
            g: None,
            b: None,
        })
        .await
    }

    async fn simple(&self, cmd: CmdKind) -> Result<Value> {
        self.command(Request {
            id: 0,
            cmd,
            udp_port: None,
            yaw_deg: None,
            pitch_deg: None,
            speed: None,
            yaw_vel: None,
            r: None,
            g: None,
            b: None,
            on: None,
        })
        .await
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
    let (mut tcp, addr) = connect_tcp(host).await?;
    let udp = UdpSocket::bind("0.0.0.0:0").await.context("udp bind")?;
    let udp_port = udp.local_addr()?.port();
    {
        let mut target = inner.target.lock().await;
        *target = addr.to_string();
    }
    eprintln!("device: connected {addr} udp {udp_port}");

    write_frame(
        &mut tcp,
        &Request {
            id: 0,
            cmd: CmdKind::Hello,
            udp_port: Some(udp_port),
            yaw_deg: None,
            pitch_deg: None,
            speed: None,
            yaw_vel: None,
            r: None,
            g: None,
            b: None,
            on: None,
        },
    )
    .await?;

    let (mut reader, mut writer) = tcp.into_split();
    let (tcp_tx, mut tcp_rx) = mpsc::channel::<Result<Value>>(8);
    let reader_task = tokio::spawn(async move {
        loop {
            let result = read_frame(&mut reader).await;
            let failed = result.is_err();
            if tcp_tx.send(result).await.is_err() || failed {
                break;
            }
        }
    });

    let outcome = drive_session(
        inner,
        addr,
        commands,
        pcm_down,
        &udp,
        &mut writer,
        &mut tcp_rx,
    )
    .await;
    reader_task.abort();
    let _ = writer.shutdown().await;
    outcome
}

async fn drive_session(
    inner: &Inner,
    addr: SocketAddr,
    commands: &mut mpsc::Receiver<Pending>,
    pcm_down: &mut mpsc::Receiver<[u8; PCM_BYTES]>,
    udp: &UdpSocket,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    tcp_rx: &mut mpsc::Receiver<Result<Value>>,
) -> Result<()> {
    let mut pending: HashMap<u32, oneshot::Sender<Value>> = HashMap::new();
    let mut assembler = JpegAssembler::new();
    let mut pcm_seq = 0u16;
    let mut keepalive = interval_at(
        Instant::now() + Duration::from_secs(4),
        Duration::from_secs(4),
    );
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut udp_buf = [0u8; UDP_MAX_PACKET];
    let mut datagram = [0u8; UDP_MAX_PACKET];
    let mut next_id = 1u32;
    let mut last_rx = Instant::now();

    loop {
        tokio::select! {
            result = tcp_rx.recv() => {
                let value = result.ok_or_else(|| anyhow!("tcp reader stopped"))??;
                last_rx = Instant::now();
                ingest_json(inner, &mut pending, value);
            }
            result = udp.recv_from(&mut udp_buf) => {
                let (len, _) = result.context("udp recv")?;
                handle_udp(inner, &mut assembler, &udp_buf[..len]);
            }
            Some(pending_cmd) = commands.recv() => {
                let mut request = pending_cmd.request;
                if request.id == 0 {
                    request.id = next_id;
                    next_id = next_id.wrapping_add(1).max(1);
                }
                pending.insert(request.id, pending_cmd.reply);
                write_frame(writer, &request).await?;
            }
            Some(pcm) = pcm_down.recv() => {
                if let Some(len) = proto::write_pcm(MediaKind::PcmDown, pcm_seq, &pcm, &mut datagram) {
                    match udp.try_send_to(&datagram[..len], SocketAddr::new(addr.ip(), CONTROL_PORT)) {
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
                    cmd: CmdKind::Health,
                    udp_port: None,
                    yaw_deg: None,
                    pitch_deg: None,
                    speed: None,
                    yaw_vel: None,
                    r: None,
                    g: None,
                    b: None,
                    on: None,
                };
                next_id = next_id.wrapping_add(1).max(1);
                write_frame(writer, &request).await?;
            }
            _ = sleep_until(last_rx + SILENCE_TIMEOUT) => {
                return Err(anyhow!("device silent"));
            }
        }
    }
}

async fn connect_tcp(host: &str) -> Result<(TcpStream, SocketAddr)> {
    let addrs: Vec<SocketAddr> = timeout(RESOLVE_TIMEOUT, lookup_host((host, CONTROL_PORT)))
        .await
        .map_err(|_| anyhow!("resolve {host} timed out"))?
        .with_context(|| format!("resolve {host}"))?
        .collect();
    if addrs.is_empty() {
        return Err(anyhow!("no addresses for {host}"));
    }
    let mut last_err = anyhow!("connect {host} failed");
    for addr in addrs {
        match timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                stream.set_nodelay(true)?;
                return Ok((stream, addr));
            }
            Ok(Err(error)) => last_err = anyhow!("tcp {addr}: {error}"),
            Err(_) => last_err = anyhow!("tcp {addr} timed out"),
        }
    }
    Err(last_err)
}

fn ingest_json(inner: &Inner, pending: &mut HashMap<u32, oneshot::Sender<Value>>, value: Value) {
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
        if let Some(reply) = pending.remove(&(id as u32)) {
            let _ = reply.send(value);
        }
    }
}

fn handle_udp(inner: &Inner, assembler: &mut JpegAssembler, packet: &[u8]) {
    let Some((header, payload)) = MediaHeader::parse(packet) else {
        inner.udp_drops.fetch_add(1, Ordering::Relaxed);
        return;
    };
    match header.kind {
        MediaKind::Jpeg => match assembler.push(header, payload) {
            Some(frame) => {
                inner.udp_frames.fetch_add(1, Ordering::Relaxed);
                let _ = inner.jpeg.send_replace(Some(frame));
            }
            None => {}
        },
        MediaKind::PcmUp => {
            let mut pcm = [0u8; PCM_BYTES];
            pcm.copy_from_slice(payload);
            let _ = inner.pcm_up.send(pcm);
        }
        MediaKind::PcmDown => {}
    }
}

async fn write_frame<W: AsyncWriteExt + Unpin>(writer: &mut W, request: &Request) -> Result<()> {
    let body = serde_json::to_vec(request)?;
    if body.len() > TCP_MAX_FRAME {
        return Err(anyhow!("control frame too large"));
    }
    writer.write_all(&(body.len() as u32).to_le_bytes()).await?;
    writer.write_all(&body).await?;
    writer.flush().await?;
    Ok(())
}

async fn read_frame<R: AsyncReadExt + Unpin>(reader: &mut R) -> Result<Value> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header).await?;
    let len = u32::from_le_bytes(header) as usize;
    if len == 0 || len > TCP_MAX_FRAME {
        return Err(anyhow!("bad control length {len}"));
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    serde_json::from_slice(&body).context("control json")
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
