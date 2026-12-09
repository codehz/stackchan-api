//! UDP client for the firmware hop: one socket carries control and media.
//!
//! Control is one protocol version ([`CONTROL_VERSION`](stackchan_proto::CONTROL_VERSION))
//! with no negotiation: `hello` succeeds only on a matching-version health
//! reply, and a version-mismatch answer ends the round with both versions
//! named in the log.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use stackchan_proto::{
    control::{self, Command, ControlMessage, ErrorCode, Health, Pose, Reply},
    JpegAssembler, MediaHeader, MediaKind, CONTROL_MAX_PAYLOAD, CONTROL_PORT, CONTROL_VERSION,
    DEFAULT_LOOK_SPEED, PCM_BYTES, UDP_HEADER_LEN, UDP_MAX_PACKET,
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
/// `hello` owns id 1 per session; commands start above it.
const HELLO_ID: u32 = 1;
const HELLO_ID_NEXT: u32 = 2;

/// Largest datagram a control message can need.
const MAX_CONTROL_PACKET: usize = UDP_HEADER_LEN + CONTROL_MAX_PAYLOAD;

/// Fresh health from a command/hello reply (`id` set) or a 1 Hz event (`id` none).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HealthView {
    pub health: Health,
    pub id: Option<u32>,
}

#[derive(Clone)]
pub struct Device {
    inner: Arc<Inner>,
}

struct Inner {
    commands: mpsc::Sender<Pending>,
    jpeg: watch::Sender<Option<Vec<u8>>>,
    health: watch::Sender<Option<(Instant, HealthView)>>,
    pose: watch::Sender<Option<(Instant, Pose)>>,
    pcm_up: broadcast::Sender<[u8; PCM_BYTES]>,
    pcm_down: mpsc::Sender<[u8; PCM_BYTES]>,
    target: Mutex<String>,
    udp_frames: AtomicU64,
    udp_drops: AtomicU64,
    jpeg_live: AtomicBool,
    /// `true` ends the supervisor; a new `Device` starts a new one.
    stop: watch::Sender<bool>,
}

struct Pending {
    command: Command,
    reply: oneshot::Sender<Reply>,
}

/// One in-flight command: its encoded datagram is replayed byte for byte on
/// retry, so a retransmission can never look like a different request.
/// Media/Still are not replayed while SCCB init is in flight.
struct PendingEntry {
    packet: [u8; MAX_CONTROL_PACKET],
    len: usize,
    expect_tag: u8,
    reply: oneshot::Sender<Reply>,
    last_sent: Instant,
    retransmit: bool,
}

impl Device {
    pub fn spawn(host: String) -> Self {
        let (commands, command_rx) = mpsc::channel(16);
        let (jpeg, _) = watch::channel(None);
        let (health, _) = watch::channel(None);
        let (pose, _) = watch::channel(None);
        let (pcm_up, _) = broadcast::channel(32);
        let (pcm_down, pcm_down_rx) = mpsc::channel(8);
        let inner = Arc::new(Inner {
            commands,
            jpeg,
            health,
            pose,
            pcm_up,
            pcm_down,
            target: Mutex::new(String::new()),
            udp_frames: AtomicU64::new(0),
            udp_drops: AtomicU64::new(0),
            jpeg_live: AtomicBool::new(false),
            stop: watch::channel(false).0,
        });
        tokio::spawn(supervisor(inner.clone(), host, command_rx, pcm_down_rx));
        Self { inner }
    }

    /// Stops the supervisor. UDP goes quiet; firmware 10 s idle is the rest.
    pub fn shutdown(&self) {
        self.inner.stop.send_replace(true);
        self.inner.jpeg_live.store(false, Ordering::Release);
        let _ = self.inner.jpeg.send_replace(None);
        let _ = self.inner.health.send_replace(None);
        let _ = self.inner.pose.send_replace(None);
    }

    pub fn subscribe_jpeg(&self) -> watch::Receiver<Option<Vec<u8>>> {
        self.inner.jpeg.subscribe()
    }

    pub fn set_jpeg_live(&self, live: bool) {
        let was = self.inner.jpeg_live.swap(live, Ordering::AcqRel);
        if !live && was {
            let _ = self.inner.jpeg.send_replace(None);
        }
    }

    pub fn health(&self) -> Option<HealthView> {
        let guard = self.inner.health.borrow();
        let (at, view) = guard.as_ref()?;
        if at.elapsed() > HEALTH_STALE {
            return None;
        }
        Some(*view)
    }

    /// Latest pose from a pose event, motion reply, or health snapshot.
    pub fn pose(&self) -> Option<Pose> {
        {
            let guard = self.inner.pose.borrow();
            if let Some((at, pose)) = guard.as_ref() {
                if at.elapsed() <= HEALTH_STALE {
                    return Some(*pose);
                }
            }
        }
        self.health()?.health.pose
    }

    pub fn subscribe_pcm(&self) -> broadcast::Receiver<[u8; PCM_BYTES]> {
        self.inner.pcm_up.subscribe()
    }

    pub async fn send_pcm_down(&self, pcm: [u8; PCM_BYTES]) {
        self.try_send_pcm_down(pcm);
    }

    pub fn try_send_pcm_down(&self, pcm: [u8; PCM_BYTES]) {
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

    pub async fn command(&self, command: Command) -> Result<Reply> {
        self.command_timeout(command, Duration::from_secs(3)).await
    }

    async fn command_timeout(&self, command: Command, wait: Duration) -> Result<Reply> {
        let (tx, rx) = oneshot::channel();
        self.inner
            .commands
            .send(Pending { command, reply: tx })
            .await
            .map_err(|_| anyhow!("device link down"))?;
        timeout(wait, rx)
            .await
            .map_err(|_| anyhow!("device command timed out"))?
            .map_err(|_| anyhow!("device command dropped"))
    }

    pub async fn look(&self, yaw_deg: f32, pitch_deg: f32, speed: Option<u16>) -> Result<Reply> {
        self.command(Command::Look {
            yaw_deg,
            pitch_deg,
            speed: speed.unwrap_or(DEFAULT_LOOK_SPEED),
        })
        .await
    }

    pub async fn drive(&self, yaw_vel: i16, pitch_deg: f32) -> Result<Reply> {
        self.command(Command::Drive { yaw_vel, pitch_deg }).await
    }

    pub async fn stop(&self) -> Result<Reply> {
        self.command(Command::Stop).await
    }

    pub async fn home(&self) -> Result<Reply> {
        self.command(Command::Home).await
    }

    pub async fn rgb(&self, r: u8, g: u8, b: u8) -> Result<Reply> {
        self.command(Command::Rgb { r, g, b }).await
    }

    pub async fn ptt(&self, on: bool) -> Result<Reply> {
        self.command(Command::Ptt { on }).await
    }

    pub async fn media(&self, camera: bool, audio: bool) -> Result<Reply> {
        self.command(Command::Media { camera, audio }).await
    }

    pub async fn still(&self) -> Result<Reply> {
        self.command_timeout(Command::Still, Duration::from_secs(8))
            .await
    }

    pub fn clear_jpeg(&self) {
        let _ = self.inner.jpeg.send_replace(None);
    }
}

async fn supervisor(
    inner: Arc<Inner>,
    host: String,
    mut commands: mpsc::Receiver<Pending>,
    mut pcm_down: mpsc::Receiver<[u8; PCM_BYTES]>,
) {
    loop {
        if stopped(&inner) {
            return;
        }
        tokio::select! {
            _ = until_stop(&inner) => return,
            result = session(&inner, &host, &mut commands, &mut pcm_down) => {
                match result {
                    Ok(()) => eprintln!("device: session closed"),
                    Err(error) => eprintln!("device: {error:#}"),
                }
            }
        }
        let _ = inner.jpeg.send_replace(None);
        inner.jpeg_live.store(false, Ordering::Release);
        let _ = inner.health.send_replace(None);
        inner.target.lock().await.clear();
        if stopped(&inner) {
            return;
        }
        tokio::select! {
            _ = until_stop(&inner) => return,
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
    }
}

fn stopped(inner: &Inner) -> bool {
    *inner.stop.borrow()
}

async fn until_stop(inner: &Inner) {
    let mut rx = inner.stop.subscribe();
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

async fn session(
    inner: &Inner,
    host: &str,
    commands: &mut mpsc::Receiver<Pending>,
    pcm_down: &mut mpsc::Receiver<[u8; PCM_BYTES]>,
) -> Result<()> {
    let addr = tokio::select! {
        _ = until_stop(inner) => return Ok(()),
        result = resolve(host) => result?,
    };
    let udp = UdpSocket::bind("0.0.0.0:0").await.context("udp bind")?;
    {
        let mut target = inner.target.lock().await;
        *target = addr.to_string();
    }
    eprintln!("device: session {addr}");

    let mut udp_buf = [0u8; UDP_MAX_PACKET];
    let health = tokio::select! {
        _ = until_stop(inner) => return Ok(()),
        result = hello(&udp, addr, &mut udp_buf) => result?,
    };
    // The hello reply is a full health body: publish it so `health()` is
    // fresh immediately instead of waiting for the next 1 Hz event.
    let _ = inner.health.send_replace(Some((
        Instant::now(),
        HealthView {
            health,
            id: Some(HELLO_ID),
        },
    )));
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

/// Send `hello` and wait for its health, resending every [`CONTROL_RETRY`].
///
/// Only a health reply with [`HELLO_ID`] from `addr` is success; a mismatch
/// answer for a version this relay does not speak fails the round immediately
/// instead of falling back.
async fn hello(
    udp: &UdpSocket,
    addr: SocketAddr,
    udp_buf: &mut [u8; UDP_MAX_PACKET],
) -> Result<Health> {
    let message = ControlMessage::Request {
        id: HELLO_ID,
        command: Command::Hello,
    };
    let mut packet = [0u8; MAX_CONTROL_PACKET];
    let len =
        control::write_packet(&message, &mut packet).ok_or_else(|| anyhow!("control encode"))?;
    let deadline = Instant::now() + CONNECT_TIMEOUT;

    loop {
        udp.send_to(&packet[..len], addr)
            .await
            .context("udp send")?;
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
            match control::parse_packet(&udp_buf[..len]) {
                Some(ControlMessage::VersionMismatch { id, supported })
                    if id == HELLO_ID && supported != CONTROL_VERSION =>
                {
                    return Err(anyhow!(
                        "control version mismatch: relay={CONTROL_VERSION}, device={supported}"
                    ));
                }
                Some(ControlMessage::Reply {
                    id,
                    reply: Reply::Health(health),
                }) if id == HELLO_ID => return Ok(health),
                _ => {}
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
            _ = until_stop(inner) => return Ok(()),
            result = udp.recv_from(udp_buf) => {
                let (len, from) = result.context("udp recv")?;
                // Stale sessions, stray scanners and other peers never touch
                // the cache or the silence timer.
                if from != addr {
                    continue;
                }
                if let Some(message) = handle_udp(inner, &mut assembler, &udp_buf[..len]) {
                    last_rx = Instant::now();
                    ingest(inner, &mut pending, message);
                }
            }
            Some(pending_cmd) = commands.recv() => {
                let id = next_id;
                next_id = next_id.wrapping_add(1).max(HELLO_ID_NEXT);
                let message = ControlMessage::Request { id, command: pending_cmd.command };
                let mut packet = [0u8; MAX_CONTROL_PACKET];
                let Some(len) = control::write_packet(&message, &mut packet) else {
                    // Nothing on the wire; report the same code the device uses
                    // for a request it cannot honour.
                    let _ = pending_cmd.reply.send(Reply::Error(ErrorCode::Cmd));
                    continue;
                };
                udp.send_to(&packet[..len], addr).await.context("udp send")?;
                pending.insert(
                    id,
                    PendingEntry {
                        packet,
                        len,
                        expect_tag: pending_cmd.command.success_tag(),
                        reply: pending_cmd.reply,
                        last_sent: Instant::now(),
                        retransmit: !matches!(
                            pending_cmd.command,
                            Command::Media { .. } | Command::Still
                        ),
                    },
                );
            }
            Some(pcm) = pcm_down.recv() => {
                if let Some(len) = stackchan_proto::write_pcm(MediaKind::PcmDown, pcm_seq, &pcm, &mut datagram) {
                    match udp.try_send_to(&datagram[..len], addr) {
                        Ok(_) => pcm_seq = pcm_seq.wrapping_add(1),
                        Err(_) => {
                            inner.udp_drops.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
            _ = keepalive.tick() => {
                if pending.values().any(|entry| !entry.retransmit) {
                    continue;
                }
                let id = next_id;
                next_id = next_id.wrapping_add(1).max(HELLO_ID_NEXT);
                let message = ControlMessage::Request { id, command: Command::Health };
                if let Some(len) = control::write_packet(&message, &mut datagram) {
                    // Fire and forget: a lost health tick only ages `health()`.
                    let _ = udp.send_to(&datagram[..len], addr).await;
                }
            }
            _ = retry.tick() => {
                let now = Instant::now();
                pending.retain(|_, entry| !entry.reply.is_closed());
                for entry in pending.values_mut() {
                    if entry.retransmit && now.duration_since(entry.last_sent) >= CONTROL_RETRY {
                        let _ = udp.send_to(&entry.packet[..entry.len], addr).await;
                        entry.last_sent = now;
                    }
                }
            }
            _ = sleep_until(last_rx + SILENCE_TIMEOUT) => {
                if pending.is_empty() {
                    return Err(anyhow!("device silent"));
                }
                last_rx = Instant::now();
            }
        }
    }
}

/// Route one datagram. Returns the control message when it carried any; media
/// is handed to the JPEG/PCM watchers and never refreshes the silence timer.
fn handle_udp(
    inner: &Inner,
    assembler: &mut JpegAssembler,
    packet: &[u8],
) -> Option<ControlMessage> {
    // Control is routed by kind before any version policy so a handshake from
    // another version still reaches the classifier.
    if packet.get(4) == Some(&(MediaKind::Control as u8)) {
        if let Some(message) = control::parse_packet(packet) {
            return Some(message);
        }
        inner.udp_drops.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let Some((header, payload)) = MediaHeader::parse(packet) else {
        inner.udp_drops.fetch_add(1, Ordering::Relaxed);
        return None;
    };
    match header.kind {
        MediaKind::Control => None,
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

fn ingest(inner: &Inner, pending: &mut HashMap<u32, PendingEntry>, message: ControlMessage) {
    match message {
        ControlMessage::HealthEvent(health) => apply_health(inner, health, None),
        ControlMessage::PoseEvent(pose) => apply_pose(inner, pose),
        ControlMessage::Reply { id, reply } => {
            match reply {
                Reply::Health(health) => apply_health(inner, health, Some(id)),
                Reply::Pose(pose) => apply_pose(inner, pose),
                _ => {}
            }
            let Some(entry) = pending.get(&id) else {
                return;
            };
            // Errors finish any pending command; a success must be the reply
            // type its command promises, or it is not an answer at all.
            let accepted = matches!(reply, Reply::Error(_)) || reply.tag() == entry.expect_tag;
            if accepted {
                if let Some(entry) = pending.remove(&id) {
                    let _ = entry.reply.send(reply);
                }
            }
        }
        _ => {}
    }
}

fn apply_pose(inner: &Inner, pose: Pose) {
    let now = Instant::now();
    let _ = inner.pose.send_replace(Some((now, pose)));
    let next = inner.health.borrow().map(|(_, mut view)| {
        view.health.pose = Some(pose);
        (now, view)
    });
    if let Some(view) = next {
        let _ = inner.health.send_replace(Some(view));
    }
}

fn apply_health(inner: &Inner, health: Health, id: Option<u32>) {
    let now = Instant::now();
    if let Some(pose) = health.pose {
        let _ = inner.pose.send_replace(Some((now, pose)));
    }
    let _ = inner
        .health
        .send_replace(Some((now, HealthView { health, id })));
}

#[cfg(test)]
mod tests {
    use super::*;
    use stackchan_proto::control::{Pose, Ssid};

    fn sample_health() -> Health {
        Health {
            uptime_ms: 4242,
            ssid: Some(Ssid::new(b"lab").unwrap()),
            ipv4: Some([10, 0, 0, 7]),
            rssi: Some(-53),
            battery_mv: Some(4012),
            pose: Some(Pose {
                yaw_deg: 12.34,
                pitch_deg: 45.0,
                spinning: true,
            }),
            camera_ok: true,
            uplink: true,
            ptt: false,
            camera_power: true,
            audio_power: true,
            screen_on: true,
            servos: true,
        }
    }

    fn test_inner() -> (
        Arc<Inner>,
        mpsc::Receiver<Pending>,
        mpsc::Receiver<[u8; PCM_BYTES]>,
    ) {
        let (commands, command_rx) = mpsc::channel(8);
        let (jpeg, _) = watch::channel(None);
        let (health, _) = watch::channel(None);
        let (pose, _) = watch::channel(None);
        let (pcm_up, _) = broadcast::channel(4);
        let (pcm_down, pcm_down_rx) = mpsc::channel(4);
        let inner = Arc::new(Inner {
            commands,
            jpeg,
            health,
            pose,
            pcm_up,
            pcm_down,
            target: Mutex::new(String::new()),
            udp_frames: AtomicU64::new(0),
            udp_drops: AtomicU64::new(0),
            jpeg_live: AtomicBool::new(false),
            stop: watch::channel(false).0,
        });
        (inner, command_rx, pcm_down_rx)
    }

    async fn bind() -> (UdpSocket, SocketAddr) {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        (socket, addr)
    }

    #[tokio::test]
    async fn hello_rejects_foreign_control_version() {
        let (device, addr) = bind().await;
        let (relay, _) = bind().await;
        let peer = tokio::spawn(async move {
            let mut buf = [0u8; UDP_MAX_PACKET];
            let (len, from) = device.recv_from(&mut buf).await.unwrap();
            assert_eq!(
                control::parse_packet(&buf[..len]),
                Some(ControlMessage::Request {
                    id: HELLO_ID,
                    command: Command::Hello
                })
            );
            let mut reply = [0u8; MAX_CONTROL_PACKET];
            let len = control::write_packet(
                &ControlMessage::VersionMismatch {
                    id: HELLO_ID,
                    supported: CONTROL_VERSION,
                },
                &mut reply,
            )
            .unwrap();
            // Pretend the device speaks a different control version.
            reply[5] = CONTROL_VERSION.wrapping_add(1);
            device.send_to(&reply[..len], from).await.unwrap();
        });

        let mut buf = [0u8; UDP_MAX_PACKET];
        let error = hello(&relay, addr, &mut buf).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "control version mismatch: relay={CONTROL_VERSION}, device={}",
                CONTROL_VERSION.wrapping_add(1)
            )
        );
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn hello_needs_health_from_target() {
        let (device, addr) = bind().await;
        let (relay, relay_addr) = bind().await;
        let (stranger, _) = bind().await;
        let expected = sample_health();
        let peer = tokio::spawn(async move {
            let mut buf = [0u8; UDP_MAX_PACKET];
            let (len, from) = device.recv_from(&mut buf).await.unwrap();
            assert_eq!(
                control::parse_packet(&buf[..len]),
                Some(ControlMessage::Request {
                    id: HELLO_ID,
                    command: Command::Hello
                })
            );
            assert_eq!(len, 17);
            let mut reply = [0u8; MAX_CONTROL_PACKET];

            // A well-formed reply of the wrong type is not a hello answer.
            let len = control::write_packet(
                &ControlMessage::Reply {
                    id: HELLO_ID,
                    reply: Reply::Ack,
                },
                &mut reply,
            )
            .unwrap();
            device.send_to(&reply[..len], from).await.unwrap();

            // Nor is a health event (it carries no id).
            let len =
                control::write_packet(&ControlMessage::HealthEvent(expected), &mut reply).unwrap();
            device.send_to(&reply[..len], from).await.unwrap();

            let len = control::write_packet(
                &ControlMessage::Reply {
                    id: HELLO_ID,
                    reply: Reply::Health(expected),
                },
                &mut reply,
            )
            .unwrap();
            // A health reply from another source is not the device.
            stranger.send_to(&reply[..len], relay_addr).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            device.send_to(&reply[..len], from).await.unwrap();
        });

        let mut buf = [0u8; UDP_MAX_PACKET];
        let health = hello(&relay, addr, &mut buf).await.unwrap();
        assert_eq!(health, expected);
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn session_replays_identical_request_and_checks_reply() {
        let (device, addr) = bind().await;
        let relay = Arc::new(bind().await.0);
        let (inner, mut commands, mut pcm_down) = test_inner();

        let (tx, mut rx) = oneshot::channel();
        inner
            .commands
            .send(Pending {
                command: Command::Rgb { r: 1, g: 2, b: 3 },
                reply: tx,
            })
            .await
            .unwrap();

        let task = {
            let relay = Arc::clone(&relay);
            let inner = Arc::clone(&inner);
            tokio::spawn(async move {
                let mut buf = [0u8; UDP_MAX_PACKET];
                drive_session(&inner, addr, &mut commands, &mut pcm_down, &relay, &mut buf).await
            })
        };

        let mut buf = [0u8; UDP_MAX_PACKET];
        let (len, from) = timeout(Duration::from_secs(1), device.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let first = buf[..len].to_vec();
        assert_eq!(
            control::parse_packet(&first),
            Some(ControlMessage::Request {
                id: HELLO_ID_NEXT,
                command: Command::Rgb { r: 1, g: 2, b: 3 }
            })
        );

        // The retry is the same datagram, byte for byte, with the same id.
        let (retry_len, _) = timeout(Duration::from_secs(2), device.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..retry_len], first.as_slice());

        // A reply under another version is ignored.
        let mut reply = [0u8; MAX_CONTROL_PACKET];
        let len = control::write_packet(
            &ControlMessage::Reply {
                id: HELLO_ID_NEXT,
                reply: Reply::Ack,
            },
            &mut reply,
        )
        .unwrap();
        let mut foreign = reply;
        foreign[5] = CONTROL_VERSION.wrapping_add(1);
        device.send_to(&foreign[..len], from).await.unwrap();

        // So is the wrong success type for an RGB command.
        let len = control::write_packet(
            &ControlMessage::Reply {
                id: HELLO_ID_NEXT,
                reply: Reply::Pose(Pose {
                    yaw_deg: 0.0,
                    pitch_deg: 45.0,
                    spinning: false,
                }),
            },
            &mut reply,
        )
        .unwrap();
        device.send_to(&reply[..len], from).await.unwrap();

        for _ in 0..5 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(rx.try_recv().is_err());
        }

        let len = control::write_packet(
            &ControlMessage::Reply {
                id: HELLO_ID_NEXT,
                reply: Reply::Ack,
            },
            &mut reply,
        )
        .unwrap();
        device.send_to(&reply[..len], from).await.unwrap();
        assert_eq!(
            timeout(Duration::from_secs(1), rx).await.unwrap().unwrap(),
            Reply::Ack
        );

        task.abort();
    }

    #[test]
    fn health_view_distinguishes_reply_and_event() {
        let (inner, _commands, _pcm) = test_inner();
        let device = Device {
            inner: Arc::clone(&inner),
        };

        inner.health.send_replace(Some((
            Instant::now(),
            HealthView {
                health: sample_health(),
                id: Some(7),
            },
        )));
        let reply = device.health().unwrap();
        assert_eq!(reply.id, Some(7));
        assert_eq!(reply.health.uptime_ms, 4242);

        inner.health.send_replace(Some((
            Instant::now(),
            HealthView {
                health: sample_health(),
                id: None,
            },
        )));
        let event = device.health().unwrap();
        assert_eq!(event.id, None);
        assert_eq!(event.health.rssi, Some(-53));
    }

    #[test]
    fn pose_event_patches_health_and_pose() {
        let (inner, _commands, _pcm) = test_inner();
        let device = Device {
            inner: Arc::clone(&inner),
        };
        let mut pending = HashMap::new();
        ingest(
            &inner,
            &mut pending,
            ControlMessage::HealthEvent(sample_health()),
        );
        let pose = Pose {
            yaw_deg: 8.75,
            pitch_deg: 30.0,
            spinning: true,
        };
        ingest(&inner, &mut pending, ControlMessage::PoseEvent(pose));
        assert_eq!(device.pose(), Some(pose));
        let health = device.health().unwrap();
        assert_eq!(health.health.pose, Some(pose));
        assert_eq!(health.id, None);

        ingest(
            &inner,
            &mut pending,
            ControlMessage::Reply {
                id: 9,
                reply: Reply::Pose(Pose {
                    yaw_deg: 1.0,
                    pitch_deg: 45.0,
                    spinning: false,
                }),
            },
        );
        assert_eq!(device.pose().unwrap().yaw_deg, 1.0);
        assert_eq!(device.health().unwrap().health.pose.unwrap().yaw_deg, 1.0);
    }

    #[tokio::test]
    async fn drive_session_returns_on_shutdown() {
        let (_peer, addr) = bind().await;
        let relay = bind().await.0;
        let (inner, mut commands, mut pcm_down) = test_inner();
        let task = {
            let inner = Arc::clone(&inner);
            tokio::spawn(async move {
                let mut buf = [0u8; UDP_MAX_PACKET];
                drive_session(&inner, addr, &mut commands, &mut pcm_down, &relay, &mut buf).await
            })
        };
        inner.stop.send_replace(true);
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
