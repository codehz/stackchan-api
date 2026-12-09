//! UDP control + media hop (`stackchan-proto`).
//!
//! One socket on 3232 carries `SCN1` binary control (kind 4) and JPEG/PCM.
//! Control bodies are one protocol version only (`CONTROL_VERSION`); a Hello
//! from another version is answered with a single 17-byte version-mismatch
//! datagram and changes nothing — no deep-idle exit, no session replace.
//! The session is the source address of the last `hello`; a `hello` from
//! another peer replaces it (`stop` + PTT off + media off, not deep idle).
//! Ten seconds without control from the session ends it and returns to deep
//! idle. Media datagrams are dropped if the socket cannot take them now;
//! control replies are sent on the awaited path so the host can retry.

mod dispatch;
mod reply;

use core::task::{Context, Poll, Waker};

use embassy_futures::select::{Either, Either3, Either4, select, select3, select4};
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{IpEndpoint, Stack};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::pubsub::WaitResult;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Ticker, Timer};
use esp_println::println;
use stackchan_proto::{
    self as proto, CONTROL_MAX_PAYLOAD, CONTROL_VERSION, MEDIA_PORT, MediaKind, UDP_HEADER_LEN,
    UDP_MAX_PACKET,
    control::{self, Command, ControlMessage, ErrorCode, Pose, Reply},
};
use static_cell::StaticCell;

use crate::audio;
use crate::camera;
use crate::hud;
use crate::motion;
use crate::power;

use dispatch::dispatch;
use reply::{health_snapshot, wire_pose};

const SESSION_IDLE: Duration = Duration::from_secs(10);
const POSE_POLL: Duration = Duration::from_millis(50);
const POSE_IDLE_POLL: Duration = Duration::from_millis(200);

static UDP_RX_META: StaticCell<[PacketMetadata; 8]> = StaticCell::new();
static UDP_RX: StaticCell<[u8; 8 * UDP_MAX_PACKET]> = StaticCell::new();
static UDP_TX_META: StaticCell<[PacketMetadata; 24]> = StaticCell::new();
static UDP_TX: StaticCell<[u8; 24 * UDP_MAX_PACKET]> = StaticCell::new();
static SESSION_DATAGRAM: StaticCell<[u8; UDP_MAX_PACKET]> = StaticCell::new();
static SESSION_UDP: StaticCell<[u8; UDP_MAX_PACKET]> = StaticCell::new();

struct SlowCmd {
    id: u32,
    dest: IpEndpoint,
    command: Command,
}

/// Media/Still run off the UDP loop so `drive_session` keeps polling.
static SLOW_CMDS: Channel<CriticalSectionRawMutex, SlowCmd, 1> = Channel::new();
static SLOW_REPLIES: Channel<CriticalSectionRawMutex, (u32, IpEndpoint, Reply), 1> = Channel::new();
/// Latest measured pose for the hop loop; overwritten if UDP is busy.
static POSE_SIGNAL: Signal<CriticalSectionRawMutex, Pose> = Signal::new();

fn is_slow(command: Command) -> bool {
    matches!(command, Command::Media { .. } | Command::Still)
}

pub fn spawn(spawner: &embassy_executor::Spawner, stack: Stack<'static>) {
    spawner.spawn(slow_cmd_task().unwrap());
    spawner.spawn(pose_report_task().unwrap());
    spawner.spawn(link_task(stack).unwrap());
}

#[embassy_executor::task]
async fn slow_cmd_task() {
    let mut ptt = false;
    loop {
        let SlowCmd { id, dest, command } = SLOW_CMDS.receive().await;
        let reply = dispatch(command, &mut ptt).await;
        SLOW_REPLIES.send((id, dest, reply)).await;
    }
}

fn pose_key(pose: motion::Pose) -> (i16, i16, bool) {
    (
        deg_tenths(pose.yaw_deg),
        deg_tenths(pose.pitch_deg),
        pose.spinning,
    )
}

fn deg_tenths(deg: f32) -> i16 {
    let scaled = deg * 10.0;
    if scaled >= 0.0 {
        (scaled + 0.5) as i16
    } else {
        (scaled - 0.5) as i16
    }
}

/// Sample servos off the UDP loop. Emit only when tenths-of-a-degree or
/// `spinning` change so a held `drive` can update the pad without 1 Hz health.
#[embassy_executor::task]
async fn pose_report_task() {
    let mut last: Option<(i16, i16, bool)> = None;
    loop {
        if !hud::snapshot().link {
            last = None;
            POSE_SIGNAL.reset();
            Timer::after(POSE_IDLE_POLL).await;
            continue;
        }
        let wait = match motion::refresh_pose().await {
            Ok(pose) => {
                let key = pose_key(pose);
                if last != Some(key) {
                    last = Some(key);
                    POSE_SIGNAL.signal(wire_pose(pose));
                }
                POSE_POLL
            }
            Err(_) => POSE_IDLE_POLL,
        };
        Timer::after(wait).await;
    }
}

#[embassy_executor::task]
async fn link_task(stack: Stack<'static>) {
    stack.wait_config_up().await;

    let mut udp = UdpSocket::new(
        stack,
        UDP_RX_META.init([PacketMetadata::EMPTY; 8]),
        UDP_RX.init([0; 8 * UDP_MAX_PACKET]),
        UDP_TX_META.init([PacketMetadata::EMPTY; 24]),
        UDP_TX.init([0; 24 * UDP_MAX_PACKET]),
    );
    if udp.bind(MEDIA_PORT).is_err() {
        println!("link: udp bind {MEDIA_PORT} failed");
        loop {
            Timer::after(Duration::from_secs(60)).await;
        }
    }

    let datagram = SESSION_DATAGRAM.init([0; UDP_MAX_PACKET]);
    let udp_buf = SESSION_UDP.init([0; UDP_MAX_PACKET]);

    println!("link: listening udp {MEDIA_PORT}");

    loop {
        power::enter_deep_idle().await;
        let (src, hello_id) = await_hello(&udp, udp_buf, datagram).await;

        power::leave_deep_idle().await;
        hud::set_link(true);
        let mut session = Some(src);
        let mut ptt = false;
        let mut last_id: Option<u32> = Some(hello_id);
        let mut last_reply = ControlMessage::Reply {
            id: hello_id,
            reply: Reply::Health(health_snapshot()),
        };
        let mut last_ctrl = Instant::now();
        println!("link: session {src}");
        if !send_control(&udp, src, &last_reply, datagram).await {
            println!("link: hello reply dropped");
        }

        let outcome = drive_session(
            &udp,
            &mut session,
            &mut ptt,
            &mut last_id,
            &mut last_reply,
            &mut last_ctrl,
            datagram,
            udp_buf,
        )
        .await;

        if ptt {
            audio::ptt_end();
        }
        drop_session().await;
        println!("link: session end ({outcome})");
    }
}

/// Wait for a `hello` control datagram from any source. Anything else is
/// dropped without a reply (no amplification while idle), except a Hello from a
/// version this firmware does not speak: that one gets the fixed mismatch
/// answer and nothing else happens.
async fn await_hello(
    udp: &UdpSocket<'_>,
    udp_buf: &mut [u8; UDP_MAX_PACKET],
    datagram: &mut [u8; UDP_MAX_PACKET],
) -> (IpEndpoint, u32) {
    loop {
        let Ok((len, meta)) = udp.recv_from(udp_buf).await else {
            continue;
        };
        let src = meta.endpoint;
        if src.port == 0 {
            continue;
        }
        let Ok(message) = control_message(&udp_buf[..len]) else {
            continue;
        };
        match message {
            ControlMessage::IncompatibleHello { id, received } => {
                println!("link: hello version {received} rejected");
                let reply = ControlMessage::VersionMismatch {
                    id,
                    supported: CONTROL_VERSION,
                };
                let _ = send_control(udp, src, &reply, datagram).await;
            }
            ControlMessage::Request {
                id,
                command: Command::Hello,
            } => return (src, id),
            _ => {}
        }
    }
}

/// Decode a control datagram; media and malformed packets are not control.
fn control_message(packet: &[u8]) -> Result<ControlMessage, ()> {
    if packet.get(4) != Some(&(MediaKind::Control as u8)) {
        return Err(());
    }
    control::parse_packet(packet).ok_or(())
}

async fn drop_session() {
    hud::set_link(false);
    let _ = motion::stop().await;
    audio::force_ptt_off();
    let _ = power::set_media(false, false).await;
}

#[allow(clippy::too_many_arguments)]
async fn drive_session(
    udp: &UdpSocket<'_>,
    session: &mut Option<IpEndpoint>,
    ptt: &mut bool,
    last_id: &mut Option<u32>,
    last_reply: &mut ControlMessage,
    last_ctrl: &mut Instant,
    datagram: &mut [u8; UDP_MAX_PACKET],
    udp_buf: &mut [u8; UDP_MAX_PACKET],
) -> &'static str {
    let mut pcm_seq = 0u16;
    let mut subscriber = audio::subscribe();
    let mut health = Ticker::every(Duration::from_secs(1));
    let mut inflight = false;

    loop {
        let audio_wait = async {
            match subscriber.as_mut() {
                Some(sub) => sub.next_message().await,
                None => core::future::pending().await,
            }
        };
        let idle_at = *last_ctrl + SESSION_IDLE;

        match select3(
            select4(
                udp.recv_from(udp_buf),
                camera::wait_for_frame(),
                audio_wait,
                select(health.next(), Timer::at(idle_at)),
            ),
            SLOW_REPLIES.receive(),
            POSE_SIGNAL.wait(),
        )
        .await
        {
            Either3::First(Either4::First(Ok((len, meta)))) => {
                let src = meta.endpoint;
                if src.port == 0 {
                    continue;
                }
                let packet = &udp_buf[..len];
                // Route by kind before any version policy: a foreign control
                // version must still reach the handshake classifier.
                if packet.get(4) == Some(&(MediaKind::Control as u8)) {
                    if let Some(message) = control::parse_packet(packet) {
                        handle_control(
                            udp,
                            session,
                            ptt,
                            last_id,
                            last_reply,
                            last_ctrl,
                            datagram,
                            src,
                            message,
                            &mut inflight,
                        )
                        .await;
                    }
                    continue;
                }
                let Some((header, payload)) = proto::MediaHeader::parse(packet) else {
                    continue;
                };
                if header.kind == MediaKind::PcmDown && *ptt && *session == Some(src) {
                    audio::send_downlink(payload);
                }
            }
            Either3::First(Either4::First(Err(_))) => {}
            Either3::First(Either4::Second(())) => {
                if !camera::wanted() {
                    continue;
                }
                match (*session, camera::latest()) {
                    (Some(endpoint), Some((seq, jpeg))) => {
                        if seq == 1 || seq.is_multiple_of(30) {
                            println!("link: jpeg seq={seq} {}B", jpeg.len());
                        }
                        send_jpeg(udp, endpoint, seq as u16, jpeg.as_slice(), datagram).await;
                    }
                    (None, _) => println!("link: frame with no session"),
                    (Some(_), None) => println!("link: frame signal with no jpeg"),
                }
            }
            Either3::First(Either4::Third(WaitResult::Message(chunk))) => {
                if let Some(endpoint) = *session
                    && let Some(len) = proto::write_pcm(MediaKind::PcmUp, pcm_seq, &chunk, datagram)
                {
                    let _ = try_send_udp(udp, &datagram[..len], endpoint);
                    pcm_seq = pcm_seq.wrapping_add(1);
                }
            }
            Either3::First(Either4::Third(WaitResult::Lagged(_))) => {}
            Either3::First(Either4::Fourth(Either::First(()))) => {
                if let Some(dest) = *session {
                    // A missed health tick is harmless: the host keeps its own
                    // staleness timer and the session stays up.
                    let event = ControlMessage::HealthEvent(health_snapshot());
                    let _ = send_control(udp, dest, &event, datagram).await;
                }
            }
            Either3::First(Either4::Fourth(Either::Second(()))) => return "idle",
            Either3::Second((id, dest, reply)) => {
                inflight = false;
                *last_id = Some(id);
                *last_reply = ControlMessage::Reply { id, reply };
                if *session == Some(dest) {
                    let _ = send_control(udp, dest, last_reply, datagram).await;
                }
            }
            Either3::Third(pose) => {
                if let Some(dest) = *session {
                    let event = ControlMessage::PoseEvent(pose);
                    if let Some(len) = control::write_packet(&event, datagram) {
                        let _ = try_send_udp(udp, &datagram[..len], dest);
                    }
                }
            }
        }
    }
}

/// Control datagram from `src`. Only the session address may command; a new
/// `hello` replaces the session, a repeat `id` resends the cached reply.
#[allow(clippy::too_many_arguments)]
async fn handle_control(
    udp: &UdpSocket<'_>,
    session: &mut Option<IpEndpoint>,
    ptt: &mut bool,
    last_id: &mut Option<u32>,
    last_reply: &mut ControlMessage,
    last_ctrl: &mut Instant,
    datagram: &mut [u8; UDP_MAX_PACKET],
    src: IpEndpoint,
    message: ControlMessage,
    inflight: &mut bool,
) {
    let (id, command) = match message {
        ControlMessage::Request { id, command } => (id, command),
        ControlMessage::IncompatibleHello { id, received } => {
            // Answered even mid-session: a version this firmware does not speak
            // must not wake, replace or interrupt the running one.
            println!("link: control version {received} rejected");
            let reply = ControlMessage::VersionMismatch {
                id,
                supported: CONTROL_VERSION,
            };
            let _ = send_control(udp, src, &reply, datagram).await;
            return;
        }
        ControlMessage::MissingArgs { id } => {
            // Known request tag with short arguments: the legacy `cmd` error,
            // answered only to the session, with no dispatch, no dedupe entry
            // and no session renewal.
            if *session == Some(src) {
                let reply = ControlMessage::Reply {
                    id,
                    reply: Reply::Error(ErrorCode::Cmd),
                };
                let _ = send_control(udp, src, &reply, datagram).await;
            }
            return;
        }
        // Replies, events and mismatch answers never command the device.
        _ => return,
    };

    if command == Command::Hello {
        if *session != Some(src) {
            if session.is_some() {
                println!("link: peer replaced");
                drop_session().await;
            }
            *session = Some(src);
            *last_id = None;
            if *ptt {
                audio::ptt_end();
                *ptt = false;
            }
            hud::set_link(true);
            println!("link: session {src}");
        }
    } else if *session != Some(src) {
        return;
    }

    *last_ctrl = Instant::now();

    if command != Command::Hello && *last_id == Some(id) {
        if *inflight {
            // Same id still running: reply when the worker finishes.
            return;
        }
    } else if is_slow(command) {
        if *inflight {
            return;
        }
        if SLOW_CMDS
            .try_send(SlowCmd {
                id,
                dest: src,
                command,
            })
            .is_err()
        {
            println!("link: slow cmd busy");
            let reply = ControlMessage::Reply {
                id,
                reply: Reply::Error(ErrorCode::Cmd),
            };
            let _ = send_control(udp, src, &reply, datagram).await;
            return;
        }
        *last_id = Some(id);
        *inflight = true;
        return;
    } else {
        *last_reply = ControlMessage::Reply {
            id,
            reply: dispatch(command, ptt).await,
        };
        *last_id = Some(id);
    }
    let _ = send_control(udp, src, last_reply, datagram).await;
}

async fn send_control(
    udp: &UdpSocket<'_>,
    dest: IpEndpoint,
    message: &ControlMessage,
    datagram: &mut [u8; UDP_MAX_PACKET],
) -> bool {
    let Some(len) = control::write_packet(message, datagram) else {
        return false;
    };
    udp.send_to(&datagram[..len], dest).await.is_ok()
}

async fn send_jpeg(
    udp: &UdpSocket<'_>,
    dest: IpEndpoint,
    seq: u16,
    jpeg: &[u8],
    datagram: &mut [u8; UDP_MAX_PACKET],
) {
    let count = proto::jpeg_frag_count(jpeg.len());
    let reliable = jpeg.len() >= 12 * 1024;
    for frag_idx in 0..count {
        let Some(len) = proto::write_jpeg_fragment(seq, jpeg, frag_idx, datagram) else {
            println!("link: jpeg encode fail seq={seq} frag={frag_idx}/{count}");
            return;
        };
        if reliable {
            if udp.send_to(&datagram[..len], dest).await.is_err() {
                println!("link: jpeg udp drop seq={seq} frag={frag_idx}/{count}");
                return;
            }
        } else if !try_send_udp(udp, &datagram[..len], dest) {
            println!("link: jpeg udp drop seq={seq} frag={frag_idx}/{count}");
            return;
        }
    }
}

fn try_send_udp(udp: &UdpSocket<'_>, buf: &[u8], dest: IpEndpoint) -> bool {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    matches!(udp.poll_send_to(buf, dest, &mut cx), Poll::Ready(Ok(())))
}

const _: () = assert!(CONTROL_MAX_PAYLOAD <= UDP_MAX_PACKET - UDP_HEADER_LEN);
