//! mDNS responder task and socket handling.

mod packet;

use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_net::{IpAddress, IpEndpoint, Stack};
use embassy_time::{Duration, Timer};
use esp_println::println;

use packet::{GROUP, PORT};

// Buffers must outlive the socket; embassy-net keeps 'static borrows.
static mut RX_META: [PacketMetadata; 4] = [PacketMetadata::EMPTY; 4];
static mut RX_BUFFER: [u8; 1024] = [0; 1024];
static mut TX_META: [PacketMetadata; 4] = [PacketMetadata::EMPTY; 4];
static mut TX_BUFFER: [u8; 1024] = [0; 1024];

/// Advertises `stackchan.local` and `_stackchan._tcp.local`.
#[embassy_executor::task]
pub async fn mdns_task(stack: Stack<'static>) -> ! {
    stack.wait_config_up().await;

    let Some(ip) = stack.config_v4().map(|config| config.address.address()) else {
        println!("mdns: no IPv4 configuration");
        loop {
            Timer::after(Duration::from_secs(60)).await;
        }
    };

    if stack.join_multicast_group(IpAddress::Ipv4(GROUP)).is_err() {
        println!("mdns: failed to join 224.0.0.251");
    }

    // SAFETY: these buffers live for the whole program and are only used by
    // this task.
    let mut socket = UdpSocket::new(
        stack,
        unsafe { &mut *core::ptr::addr_of_mut!(RX_META) },
        unsafe { &mut *core::ptr::addr_of_mut!(RX_BUFFER) },
        unsafe { &mut *core::ptr::addr_of_mut!(TX_META) },
        unsafe { &mut *core::ptr::addr_of_mut!(TX_BUFFER) },
    );
    if socket.bind(PORT).is_err() {
        println!("mdns: failed to bind port {PORT}");
        loop {
            Timer::after(Duration::from_secs(60)).await;
        }
    }

    let group_endpoint = IpEndpoint::new(IpAddress::Ipv4(GROUP), PORT);
    let mut announcement = [0u8; 512];
    if let Some(len) = packet::build_announcement(ip, &mut announcement) {
        // RFC 6762 §8.3: announce at least twice, one second apart.
        for _ in 0..2 {
            if socket
                .send_to(&announcement[..len], group_endpoint)
                .await
                .is_err()
            {
                println!("mdns: announcement send failed");
            }
            Timer::after(Duration::from_secs(1)).await;
        }
    }
    println!("mdns: stackchan.local ready");

    let mut query = [0u8; 512];
    let mut reply = [0u8; 512];
    loop {
        let Ok((len, meta)) = socket.recv_from(&mut query).await else {
            continue;
        };
        let Some(response) = packet::build_response(&query[..len], ip, &mut reply) else {
            continue;
        };
        let destination = if response.unicast {
            meta.endpoint
        } else {
            group_endpoint
        };
        let _ = socket.send_to(&reply[..response.len], destination).await;
    }
}
