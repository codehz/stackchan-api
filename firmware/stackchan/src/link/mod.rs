//! UDP control + media hop (`stackchan-proto`).
//!
//! One socket on 3232 carries `SCN1` control JSON (kind 4) and JPEG/PCM.
//! The session is the source address of the last `hello`; a `hello` from
//! another peer replaces it (`stop` + PTT off + media off, not deep idle).
//! Ten seconds without control from the session ends it and returns to deep
//! idle. Media datagrams are dropped if the socket cannot take them now;
//! control replies are sent on the awaited path so the host can retry.

mod dispatch;
mod reply;

use core::task::{Context, Poll, Waker};

use embassy_futures::select::{Either, Either4, select, select4};
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{IpEndpoint, Stack};
use embassy_sync::pubsub::WaitResult;
use embassy_time::{Duration, Instant, Ticker, Timer};
use esp_println::println;
use stackchan_proto::{
    self as proto, CONTROL_MAX_JSON, CmdKind, MEDIA_PORT, MediaKind, Request, UDP_MAX_PACKET,
};
use static_cell::StaticCell;

use crate::audio;
use crate::camera;
use crate::hud;
use crate::motion;
use crate::power;

use dispatch::dispatch;
use reply::{Frame, health_event, health_reply};

const SESSION_IDLE: Duration = Duration::from_secs(10);

static UDP_RX_META: StaticCell<[PacketMetadata; 8]> = StaticCell::new();
static UDP_RX: StaticCell<[u8; 8 * UDP_MAX_PACKET]> = StaticCell::new();
static UDP_TX_META: StaticCell<[PacketMetadata; 24]> = StaticCell::new();
static UDP_TX: StaticCell<[u8; 24 * UDP_MAX_PACKET]> = StaticCell::new();
static SESSION_DATAGRAM: StaticCell<[u8; UDP_MAX_PACKET]> = StaticCell::new();
static SESSION_UDP: StaticCell<[u8; UDP_MAX_PACKET]> = StaticCell::new();

pub fn spawn(spawner: &embassy_executor::Spawner, stack: Stack<'static>) {
    spawner.spawn(link_task(stack).unwrap());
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
        let (src, hello_id) = await_hello(&udp, udp_buf).await;

        power::leave_deep_idle().await;
        hud::set_link(true);
        let mut session = Some(src);
        let mut ptt = false;
        let mut last_id: Option<u32> = Some(hello_id);
        let mut last_reply = health_reply(hello_id);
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
/// dropped without a reply (no amplification while idle).
async fn await_hello(udp: &UdpSocket<'_>, udp_buf: &mut [u8; UDP_MAX_PACKET]) -> (IpEndpoint, u32) {
    loop {
        let Ok((len, meta)) = udp.recv_from(udp_buf).await else {
            continue;
        };
        let src = meta.endpoint;
        if src.port == 0 {
            continue;
        }
        let Some((header, payload)) = proto::MediaHeader::parse(&udp_buf[..len]) else {
            continue;
        };
        if header.kind != MediaKind::Control {
            continue;
        }
        let Ok((request, _)) = serde_json_core::from_slice::<Request>(payload) else {
            continue;
        };
        if request.cmd == CmdKind::Hello {
            return (src, request.id);
        }
    }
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
    last_reply: &mut Frame,
    last_ctrl: &mut Instant,
    datagram: &mut [u8; UDP_MAX_PACKET],
    udp_buf: &mut [u8; UDP_MAX_PACKET],
) -> &'static str {
    let mut pcm_seq = 0u16;
    let mut subscriber = audio::subscribe();
    let mut health = Ticker::every(Duration::from_secs(1));

    loop {
        let audio_wait = async {
            match subscriber.as_mut() {
                Some(sub) => sub.next_message().await,
                None => core::future::pending().await,
            }
        };
        let idle_at = *last_ctrl + SESSION_IDLE;

        match select4(
            udp.recv_from(udp_buf),
            camera::wait_for_frame(),
            audio_wait,
            select(health.next(), Timer::at(idle_at)),
        )
        .await
        {
            Either4::First(Ok((len, meta))) => {
                let src = meta.endpoint;
                let Some((header, payload)) = proto::MediaHeader::parse(&udp_buf[..len]) else {
                    continue;
                };
                match header.kind {
                    MediaKind::Control => {
                        let Ok((request, _)) = serde_json_core::from_slice::<Request>(payload)
                        else {
                            continue;
                        };
                        handle_control(
                            udp, session, ptt, last_id, last_reply, last_ctrl, datagram, src,
                            request,
                        )
                        .await;
                    }
                    MediaKind::PcmDown => {
                        if *ptt && *session == Some(src) {
                            audio::send_downlink(payload);
                        }
                    }
                    MediaKind::Jpeg | MediaKind::PcmUp => {}
                }
            }
            Either4::First(Err(_)) => {}
            Either4::Second(()) => {
                if let (Some(endpoint), Some((seq, jpeg))) = (*session, camera::latest()) {
                    send_jpeg(udp, endpoint, seq as u16, jpeg.as_slice(), datagram);
                }
            }
            Either4::Third(WaitResult::Message(chunk)) => {
                if let Some(endpoint) = *session
                    && let Some(len) = proto::write_pcm(MediaKind::PcmUp, pcm_seq, &chunk, datagram)
                {
                    let _ = try_send_udp(udp, &datagram[..len], endpoint);
                    pcm_seq = pcm_seq.wrapping_add(1);
                }
            }
            Either4::Third(WaitResult::Lagged(_)) => {}
            Either4::Fourth(Either::First(())) => {
                if let Some(dest) = *session {
                    // A missed health tick is harmless: the host keeps its own
                    // staleness timer and the session stays up.
                    let _ = send_control(udp, dest, &health_event(), datagram).await;
                }
            }
            Either4::Fourth(Either::Second(())) => return "idle",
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
    last_reply: &mut Frame,
    last_ctrl: &mut Instant,
    datagram: &mut [u8; UDP_MAX_PACKET],
    src: IpEndpoint,
    request: Request,
) {
    if request.cmd == CmdKind::Hello {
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

    if request.cmd != CmdKind::Hello && *last_id == Some(request.id) {
        // Host retry while the original command is still in flight: resend the
        // cached body instead of running the hardware work twice.
    } else {
        let id = request.id;
        *last_reply = dispatch(request, ptt).await;
        *last_id = Some(id);
    }
    let _ = send_control(udp, src, last_reply, datagram).await;
}

async fn send_control(
    udp: &UdpSocket<'_>,
    dest: IpEndpoint,
    body: &Frame,
    datagram: &mut [u8; UDP_MAX_PACKET],
) -> bool {
    let Some(len) = proto::write_control(body.as_bytes(), datagram) else {
        return false;
    };
    udp.send_to(&datagram[..len], dest).await.is_ok()
}

fn send_jpeg(
    udp: &UdpSocket<'_>,
    dest: IpEndpoint,
    seq: u16,
    jpeg: &[u8],
    datagram: &mut [u8; UDP_MAX_PACKET],
) {
    let count = proto::jpeg_frag_count(jpeg.len());
    for frag_idx in 0..count {
        let Some(len) = proto::write_jpeg_fragment(seq, jpeg, frag_idx, datagram) else {
            return;
        };
        if !try_send_udp(udp, &datagram[..len], dest) {
            return;
        }
    }
}

fn try_send_udp(udp: &UdpSocket<'_>, buf: &[u8], dest: IpEndpoint) -> bool {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    matches!(udp.poll_send_to(buf, dest, &mut cx), Poll::Ready(Ok(())))
}

const _: () = assert!(CONTROL_MAX_JSON <= UDP_MAX_PACKET - proto::UDP_HEADER_LEN);
