//! TCP control + UDP media hop (`stackchan-proto`).
//!
//! One control session at a time: a second TCP accept aborts the first.
//! JPEG/PCM go out as `SCN1` datagrams and are dropped if the UDP socket
//! cannot take them immediately.

use core::fmt::Write as _;
use core::task::{Context, Poll, Waker};

use embassy_futures::select::{Either, Either4, select, select4};
use embassy_net::tcp::TcpSocket;
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{IpEndpoint, Stack};
use embassy_sync::pubsub::WaitResult;
use embassy_time::{Duration, Instant, Ticker, Timer};
use esp_println::println;
use heapless::String;
use stackchan_proto::{
    self as proto, CONTROL_PORT, CmdKind, MEDIA_PORT, MediaKind, Request, TCP_MAX_FRAME,
    UDP_MAX_PACKET,
};
use static_cell::StaticCell;

use crate::audio;
use crate::camera;
use crate::hud;
use crate::motion::{self, Pose};
use crate::power;

type Frame = String<TCP_MAX_FRAME>;

static UDP_RX_META: StaticCell<[PacketMetadata; 8]> = StaticCell::new();
static UDP_RX: StaticCell<[u8; 8 * UDP_MAX_PACKET]> = StaticCell::new();
static UDP_TX_META: StaticCell<[PacketMetadata; 24]> = StaticCell::new();
static UDP_TX: StaticCell<[u8; 24 * UDP_MAX_PACKET]> = StaticCell::new();
static TCP_A_RX: StaticCell<[u8; 2048]> = StaticCell::new();
static TCP_A_TX: StaticCell<[u8; 2048]> = StaticCell::new();
static TCP_B_RX: StaticCell<[u8; 2048]> = StaticCell::new();
static TCP_B_TX: StaticCell<[u8; 2048]> = StaticCell::new();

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
                run_session(&mut session, &udp),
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

async fn run_session(socket: &mut TcpSocket<'_>, udp: &UdpSocket<'_>) {
    let peer = socket.remote_endpoint();
    println!("link: connected {peer:?}");
    hud::set_link(true);

    let mut dest: Option<IpEndpoint> = None;
    let mut pcm_seq = 0u16;
    let mut ptt = false;
    let mut subscriber = audio::subscribe();
    let mut health = Ticker::every(Duration::from_secs(1));
    let mut datagram = [0u8; UDP_MAX_PACKET];
    let mut udp_buf = [0u8; UDP_MAX_PACKET];

    let outcome = drive_session(
        socket,
        udp,
        &mut dest,
        &mut pcm_seq,
        &mut ptt,
        &mut subscriber,
        &mut health,
        &mut datagram,
        &mut udp_buf,
        peer,
    )
    .await;

    if ptt {
        audio::ptt_end();
    } else {
        audio::force_ptt_off();
    }
    let _ = motion::stop().await;
    let _ = power::set_media(false, false).await;
    hud::set_link(false);
    println!("link: session end ({outcome})");
}

async fn drive_session(
    socket: &mut TcpSocket<'_>,
    udp: &UdpSocket<'_>,
    dest: &mut Option<IpEndpoint>,
    pcm_seq: &mut u16,
    ptt: &mut bool,
    subscriber: &mut Option<audio::UplinkSubscriber>,
    health: &mut Ticker,
    datagram: &mut [u8; UDP_MAX_PACKET],
    udp_buf: &mut [u8; UDP_MAX_PACKET],
    peer: Option<IpEndpoint>,
) -> &'static str {
    let mut tcp_buf = [0u8; 4 + TCP_MAX_FRAME];
    let mut tcp_have = 0usize;
    loop {
        if dest.is_none() {
            match read_request(socket).await {
                Ok(request) => {
                    if let Err(reason) = handle_request(socket, dest, ptt, peer, request).await {
                        return reason;
                    }
                }
                Err(reason) => return reason,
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
            Either4::First(()) => match pull_requests(socket, &mut tcp_buf, &mut tcp_have).await {
                Ok(requests) => {
                    for request in requests {
                        if let Err(reason) = handle_request(socket, dest, ptt, peer, request).await
                        {
                            return reason;
                        }
                    }
                }
                Err(reason) => return reason,
            },
            Either4::Second(()) => {
                if let (Some(endpoint), Some((seq, jpeg))) = (*dest, camera::latest()) {
                    send_jpeg(udp, endpoint, seq as u16, jpeg.as_slice(), datagram);
                }
            }
            Either4::Third(WaitResult::Message(chunk)) => {
                if let Some(endpoint) = *dest {
                    if let Some(len) =
                        proto::write_pcm(MediaKind::PcmUp, *pcm_seq, &chunk, datagram)
                    {
                        let _ = try_send_udp(udp, &datagram[..len], endpoint);
                        *pcm_seq = pcm_seq.wrapping_add(1);
                    }
                }
            }
            Either4::Third(WaitResult::Lagged(_)) => {}
            Either4::Fourth(Either::First(Ok((len, meta)))) => {
                if *ptt {
                    if let Some((header, payload)) = proto::MediaHeader::parse(&udp_buf[..len])
                        && header.kind == MediaKind::PcmDown
                    {
                        let _ = meta;
                        audio::send_downlink(payload);
                    }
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

async fn handle_request(
    socket: &mut TcpSocket<'_>,
    dest: &mut Option<IpEndpoint>,
    ptt: &mut bool,
    peer: Option<IpEndpoint>,
    request: Request,
) -> Result<(), &'static str> {
    let body = dispatch(request, dest, ptt, peer).await;
    write_frame(socket, &body).await.map_err(|()| "write")
}

async fn dispatch(
    request: Request,
    dest: &mut Option<IpEndpoint>,
    ptt: &mut bool,
    peer: Option<IpEndpoint>,
) -> Frame {
    match request.cmd {
        CmdKind::Hello => match (peer, request.udp_port) {
            (Some(endpoint), Some(port)) if port != 0 => {
                *dest = Some(IpEndpoint::new(endpoint.addr, port));
                println!("link: media -> {}:{}", endpoint.addr, port);
                health_reply(request.id)
            }
            _ => fail(request.id, "cmd"),
        },
        CmdKind::Health => health_reply(request.id),
        CmdKind::Look => {
            hud::activity();
            let (Some(yaw), Some(pitch)) = (request.yaw_deg, request.pitch_deg) else {
                return fail(request.id, "cmd");
            };
            match motion::look(yaw, pitch, request.look_speed()).await {
                Ok(pose) => pose_reply(request.id, pose),
                Err(error) => motion_fail(request.id, error),
            }
        }
        CmdKind::Spin => {
            hud::activity();
            let Some(yaw_vel) = request.yaw_vel else {
                return fail(request.id, "cmd");
            };
            match motion::spin(yaw_vel).await {
                Ok(()) => match motion::refresh_pose().await {
                    Ok(pose) => pose_reply(request.id, pose),
                    Err(error) => motion_fail(request.id, error),
                },
                Err(error) => motion_fail(request.id, error),
            }
        }
        CmdKind::Stop => {
            hud::activity();
            match motion::stop().await {
                Ok(pose) => pose_reply(request.id, pose),
                Err(error) => motion_fail(request.id, error),
            }
        }
        CmdKind::Home => {
            hud::activity();
            match motion::home().await {
                Ok(pose) => pose_reply(request.id, pose),
                Err(error) => motion_fail(request.id, error),
            }
        }
        CmdKind::Rgb => {
            hud::activity();
            let (Some(r), Some(g), Some(b)) = (request.r, request.g, request.b) else {
                return fail(request.id, "cmd");
            };
            match crate::bsp::i2c::set_rgb(r, g, b).await {
                Ok(()) => ok(request.id),
                Err(rgb_error) => {
                    println!("link: rgb failed: {rgb_error:?}");
                    fail(request.id, "rgb")
                }
            }
        }
        CmdKind::Ptt => {
            hud::activity();
            let Some(on) = request.on else {
                return fail(request.id, "cmd");
            };
            if on && !audio::wanted() {
                return fail(request.id, "audio");
            }
            if on {
                if !*ptt {
                    *ptt = true;
                    audio::ptt_begin();
                }
            } else if *ptt {
                *ptt = false;
                audio::ptt_end();
            }
            ok(request.id)
        }
        CmdKind::Media => {
            let (Some(camera), Some(audio_on)) = (request.camera, request.audio) else {
                return fail(request.id, "cmd");
            };
            match power::set_media(camera, audio_on).await {
                Ok(()) => ok(request.id),
                Err(code) => fail(request.id, code),
            }
        }
    }
}

async fn pull_requests(
    socket: &mut TcpSocket<'_>,
    buf: &mut [u8],
    have: &mut usize,
) -> Result<heapless::Vec<Request, 4>, &'static str> {
    if *have >= buf.len() {
        return Err("overflow");
    }
    match socket.read(&mut buf[*have..]).await {
        Ok(0) => return Err("eof"),
        Ok(n) => *have += n,
        Err(_) => return Err("read"),
    }
    let mut out = heapless::Vec::new();
    loop {
        match take_request(buf, have)? {
            Some(request) => {
                if out.push(request).is_err() {
                    break;
                }
            }
            None => break,
        }
    }
    Ok(out)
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

async fn read_request(socket: &mut TcpSocket<'_>) -> Result<Request, &'static str> {
    let mut header = [0u8; 4];
    read_exact(socket, &mut header).await?;
    let len = u32::from_le_bytes(header) as usize;
    if len == 0 || len > TCP_MAX_FRAME {
        return Err("length");
    }
    let mut body = [0u8; TCP_MAX_FRAME];
    read_exact(socket, &mut body[..len]).await?;
    match serde_json_core::from_slice::<Request>(&body[..len]) {
        Ok((request, _)) => Ok(request),
        Err(_) => Err("json"),
    }
}

async fn read_exact(socket: &mut TcpSocket<'_>, buf: &mut [u8]) -> Result<(), &'static str> {
    let mut filled = 0;
    while filled < buf.len() {
        match socket.read(&mut buf[filled..]).await {
            Ok(0) => return Err("eof"),
            Ok(n) => filled += n,
            Err(_) => return Err("read"),
        }
    }
    Ok(())
}

async fn write_frame(socket: &mut TcpSocket<'_>, body: &Frame) -> Result<(), ()> {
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

fn ok(id: u32) -> Frame {
    let mut body = Frame::new();
    let _ = write!(&mut body, "{{\"id\":{id},\"ok\":true}}");
    body
}

fn fail(id: u32, code: &str) -> Frame {
    let mut body = Frame::new();
    let _ = write!(
        &mut body,
        "{{\"id\":{id},\"ok\":false,\"error\":\"{code}\"}}"
    );
    body
}

fn motion_fail(id: u32, error: motion::MotionError) -> Frame {
    println!("link: motion error: {error:?}");
    fail(id, "servo")
}

fn pose_reply(id: u32, pose: Pose) -> Frame {
    let mut body = Frame::new();
    let _ = write!(
        &mut body,
        "{{\"id\":{id},\"ok\":true,\"pose\":{{\"yaw_deg\":{:.1},\"pitch_deg\":{:.1},\"spinning\":{}}}}}",
        pose.yaw_deg, pose.pitch_deg, pose.spinning
    );
    body
}

fn health_reply(id: u32) -> Frame {
    let mut body = Frame::new();
    let _ = write!(&mut body, "{{\"id\":{id},\"ok\":true,");
    append_health(&mut body);
    let _ = body.push('}');
    body
}

fn health_event() -> Frame {
    let mut body = Frame::new();
    let _ = body.push_str("{\"ev\":\"health\",");
    append_health(&mut body);
    let _ = body.push('}');
    body
}

fn append_health(body: &mut Frame) {
    let status = hud::snapshot();
    let uptime = Instant::now().as_millis();
    let _ = write!(body, "\"uptime_ms\":{uptime},\"wifi\":{{");
    match status.ssid {
        Some(ssid) => {
            let _ = body.push_str("\"ssid\":");
            write_json_string(body, ssid.as_str());
        }
        None => {
            let _ = body.push_str("\"ssid\":null");
        }
    }
    let _ = body.push_str(",\"ip\":");
    match status.ip {
        Some(ip) => {
            let _ = write!(body, "\"{ip}\"");
        }
        None => {
            let _ = body.push_str("null");
        }
    }
    let _ = body.push_str(",\"rssi\":");
    match status.rssi {
        Some(rssi) => {
            let _ = write!(body, "{rssi}");
        }
        None => {
            let _ = body.push_str("null");
        }
    }
    let _ = body.push_str("},\"battery_mv\":");
    match status.battery_mv {
        Some(millivolts) => {
            let _ = write!(body, "{millivolts}");
        }
        None => {
            let _ = body.push_str("null");
        }
    }
    let _ = body.push_str(",\"pose\":");
    match (status.yaw_deg, status.pitch_deg) {
        (Some(yaw), Some(pitch)) => {
            let _ = write!(
                body,
                "{{\"yaw_deg\":{yaw:.1},\"pitch_deg\":{pitch:.1},\"spinning\":{}}}",
                status.spinning
            );
        }
        _ => {
            let _ = body.push_str("null");
        }
    }
    let _ = write!(
        body,
        ",\"camera\":\"{}\",\"audio\":{{\"uplink\":{},\"ptt\":{}}},\"power\":{{\"camera\":{},\"audio\":{},\"screen\":{},\"servos\":{}}}",
        if status.camera_ok == Some(true) {
            "ok"
        } else {
            "fail"
        },
        audio::uplink_live(),
        audio::ptt_active(),
        status.camera_power,
        status.audio_power,
        status.screen_on,
        status.servos,
    );
}

fn write_json_string(out: &mut Frame, text: &str) {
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
