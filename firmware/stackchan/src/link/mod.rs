//! TCP control + UDP media hop (`stackchan-proto`).
//!
//! One control session at a time: a second TCP accept aborts the first.
//! JPEG/PCM go out as `SCN1` datagrams and are dropped if the UDP socket
//! cannot take them immediately.

mod dispatch;
mod reply;

use core::task::{Context, Poll, Waker};

use embassy_futures::select::{Either, Either4, select, select4};
use embassy_net::tcp::TcpSocket;
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{IpEndpoint, Stack};
use embassy_sync::pubsub::WaitResult;
use embassy_time::{Duration, Ticker, Timer};
use esp_println::println;
use stackchan_proto::{
    self as proto, CONTROL_PORT, MEDIA_PORT, MediaKind, Request, TCP_MAX_FRAME, UDP_MAX_PACKET,
};
use static_cell::StaticCell;

use crate::audio;
use crate::camera;
use crate::hud;
use crate::motion;
use crate::power;

use dispatch::handle_request;
use reply::{Frame, health_event};

static UDP_RX_META: StaticCell<[PacketMetadata; 8]> = StaticCell::new();
static UDP_RX: StaticCell<[u8; 8 * UDP_MAX_PACKET]> = StaticCell::new();
static UDP_TX_META: StaticCell<[PacketMetadata; 24]> = StaticCell::new();
static UDP_TX: StaticCell<[u8; 24 * UDP_MAX_PACKET]> = StaticCell::new();
static TCP_A_RX: StaticCell<[u8; 2048]> = StaticCell::new();
static TCP_A_TX: StaticCell<[u8; 2048]> = StaticCell::new();
static TCP_B_RX: StaticCell<[u8; 2048]> = StaticCell::new();
static TCP_B_TX: StaticCell<[u8; 2048]> = StaticCell::new();
static SESSION_DATAGRAM: StaticCell<[u8; UDP_MAX_PACKET]> = StaticCell::new();
static SESSION_UDP: StaticCell<[u8; UDP_MAX_PACKET]> = StaticCell::new();
static SESSION_TCP: StaticCell<[u8; 4 + TCP_MAX_FRAME]> = StaticCell::new();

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
    let tcp_buf = SESSION_TCP.init([0; 4 + TCP_MAX_FRAME]);
    let mut session = TcpSocket::new(stack, TCP_A_RX.init([0; 2048]), TCP_A_TX.init([0; 2048]));
    let mut incoming = TcpSocket::new(stack, TCP_B_RX.init([0; 2048]), TCP_B_TX.init([0; 2048]));
    loop {
        prepare_socket(&mut session);
        println!("link: listening tcp {CONTROL_PORT}");
        power::enter_deep_idle().await;
        if session.accept(CONTROL_PORT).await.is_err() {
            reset_socket(&mut session).await;
            Timer::after(Duration::from_millis(200)).await;
            continue;
        }
        power::leave_deep_idle().await;

        loop {
            prepare_socket(&mut incoming);
            match select(
                run_session(&mut session, &udp, datagram, udp_buf, tcp_buf),
                incoming.accept(CONTROL_PORT),
            )
            .await
            {
                Either::First(()) => {
                    reset_socket(&mut session).await;
                    break;
                }
                Either::Second(Ok(())) => {
                    println!("link: peer replaced");
                    drop_session().await;
                    reset_socket(&mut session).await;
                    core::mem::swap(&mut session, &mut incoming);
                }
                Either::Second(Err(_)) => {
                    reset_socket(&mut incoming).await;
                    Timer::after(Duration::from_millis(200)).await;
                }
            }
        }
    }
}

fn prepare_socket(socket: &mut TcpSocket<'_>) {
    socket.set_timeout(Some(Duration::from_secs(10)));
    socket.set_nagle_enabled(false);
}

async fn reset_socket(socket: &mut TcpSocket<'_>) {
    socket.abort();
    let _ = socket.flush().await;
}

async fn drop_session() {
    hud::set_link(false);
    let _ = motion::stop().await;
    audio::force_ptt_off();
    let _ = power::set_media(false, false).await;
}

async fn run_session(
    socket: &mut TcpSocket<'_>,
    udp: &UdpSocket<'_>,
    datagram: &mut [u8; UDP_MAX_PACKET],
    udp_buf: &mut [u8; UDP_MAX_PACKET],
    tcp_buf: &mut [u8],
) {
    let peer = socket.remote_endpoint();
    println!("link: connected {peer:?}");
    hud::set_link(true);

    let mut ptt = false;
    let outcome = drive_session(socket, udp, &mut ptt, datagram, udp_buf, tcp_buf, peer).await;

    if ptt {
        audio::ptt_end();
    }
    drop_session().await;
    println!("link: session end ({outcome})");
}

async fn drive_session(
    socket: &mut TcpSocket<'_>,
    udp: &UdpSocket<'_>,
    ptt: &mut bool,
    datagram: &mut [u8; UDP_MAX_PACKET],
    udp_buf: &mut [u8; UDP_MAX_PACKET],
    tcp_buf: &mut [u8],
    peer: Option<IpEndpoint>,
) -> &'static str {
    let mut dest: Option<IpEndpoint> = None;
    let mut pcm_seq = 0u16;
    let mut subscriber = audio::subscribe();
    let mut health = Ticker::every(Duration::from_secs(1));
    let mut tcp_have = 0usize;

    loop {
        loop {
            match take_request(tcp_buf, &mut tcp_have) {
                Ok(Some(request)) => {
                    if let Err(reason) = handle_request(socket, &mut dest, ptt, peer, request).await
                    {
                        return reason;
                    }
                }
                Ok(None) => break,
                Err(reason) => return reason,
            }
        }

        if dest.is_none() {
            socket.wait_read_ready().await;
            if let Err(reason) = fill_tcp(socket, tcp_buf, &mut tcp_have).await {
                return reason;
            }
            continue;
        }

        let audio_wait = async {
            match subscriber.as_mut() {
                Some(sub) => sub.next_message().await,
                None => core::future::pending().await,
            }
        };

        match select4(
            socket.wait_read_ready(),
            camera::wait_for_frame(),
            audio_wait,
            select(udp.recv_from(udp_buf), health.next()),
        )
        .await
        {
            Either4::First(()) => {
                if let Err(reason) = fill_tcp(socket, tcp_buf, &mut tcp_have).await {
                    return reason;
                }
            }
            Either4::Second(()) => {
                if let (Some(endpoint), Some((seq, jpeg))) = (dest, camera::latest()) {
                    send_jpeg(udp, endpoint, seq as u16, jpeg.as_slice(), datagram);
                }
            }
            Either4::Third(WaitResult::Message(chunk)) => {
                if let Some(endpoint) = dest
                    && let Some(len) = proto::write_pcm(MediaKind::PcmUp, pcm_seq, &chunk, datagram)
                {
                    let _ = try_send_udp(udp, &datagram[..len], endpoint);
                    pcm_seq = pcm_seq.wrapping_add(1);
                }
            }
            Either4::Third(WaitResult::Lagged(_)) => {}
            Either4::Fourth(Either::First(Ok((len, meta)))) => {
                if *ptt
                    && let Some((header, payload)) = proto::MediaHeader::parse(&udp_buf[..len])
                    && header.kind == MediaKind::PcmDown
                {
                    let _ = meta;
                    audio::send_downlink(payload);
                }
            }
            Either4::Fourth(Either::First(Err(_))) => {}
            Either4::Fourth(Either::Second(())) => {
                if write_frame(socket, &health_event()).await.is_err() {
                    return "write";
                }
            }
        }
    }
}

async fn fill_tcp(
    socket: &mut TcpSocket<'_>,
    buf: &mut [u8],
    have: &mut usize,
) -> Result<(), &'static str> {
    if *have >= buf.len() {
        return Err("overflow");
    }
    match socket.read(&mut buf[*have..]).await {
        Ok(0) => Err("eof"),
        Ok(n) => {
            *have += n;
            Ok(())
        }
        Err(_) => Err("read"),
    }
}

fn take_request(buf: &mut [u8], have: &mut usize) -> Result<Option<Request>, &'static str> {
    if *have < 4 {
        return Ok(None);
    }
    let len = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len == 0 || len > TCP_MAX_FRAME {
        return Err("length");
    }
    if *have < 4 + len {
        return Ok(None);
    }
    let (request, _) =
        serde_json_core::from_slice::<Request>(&buf[4..4 + len]).map_err(|_| "json")?;
    let used = 4 + len;
    buf.copy_within(used..*have, 0);
    *have -= used;
    Ok(Some(request))
}

pub(super) async fn write_frame(socket: &mut TcpSocket<'_>, body: &Frame) -> Result<(), ()> {
    let header = (body.len() as u32).to_le_bytes();
    write_all(socket, &header).await?;
    write_all(socket, body.as_bytes()).await
}

async fn write_all(socket: &mut TcpSocket<'_>, mut buf: &[u8]) -> Result<(), ()> {
    while !buf.is_empty() {
        match socket.write(buf).await {
            Ok(0) | Err(_) => return Err(()),
            Ok(n) => buf = &buf[n..],
        }
    }
    Ok(())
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
