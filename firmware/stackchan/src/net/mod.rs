//! Wi-Fi station, DHCP and the network stack.
//!
//! The controller and the interface live in one task: the controller must stay
//! alive for the lifetime of the stack, and the embassy-net runner is polled in
//! the same task after the initial association.

pub mod mdns;

use embassy_executor::Spawner;
use embassy_net::{Config, StackResources};
use embassy_time::{Duration, Timer, with_timeout};
use esp_hal::peripherals::WIFI;
use esp_println::println;
use esp_radio::wifi::{
    AuthenticationMethodConfig, Config as WifiConfig, Interface, WifiController, sta::StationConfig,
};
use static_cell::StaticCell;

use crate::provision::Credentials;

static RESOURCES: StaticCell<StackResources<8>> = StaticCell::new();

/// Connects the station and then runs the network stack forever.
#[embassy_executor::task]
pub async fn wifi_task(
    spawner: Spawner,
    credentials: Credentials,
    wifi: WIFI<'static>,
) -> ! {
    let interface = Interface::station();
    let seed = {
        let mac = interface.mac_address();
        u64::from_le_bytes([mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], 0, 0])
    };

    let mut controller = match WifiController::new(wifi, Default::default()) {
        Ok(controller) => controller,
        Err(error) => {
            println!("wifi: init failed: {error:?}");
            idle().await
        }
    };

    let station_config = WifiConfig::Station(
        StationConfig::default()
            .with_ssid(
                credentials
                    .ssid()
                    .try_into()
                    .expect("credentials are validated on save"),
            )
            .with_authentication(AuthenticationMethodConfig::WpaWpa2Personal(
                credentials
                    .password()
                    .try_into()
                    .expect("credentials are validated on save"),
            )),
    );
    if let Err(error) = controller.set_config(&station_config) {
        println!("wifi: set_config failed: {error:?}");
        idle().await
    }

    loop {
        match with_timeout(Duration::from_secs(15), controller.connect_async()).await {
            Ok(Ok(info)) => {
                println!("wifi: connected ssid={} channel={}", info.ssid.as_str(), info.channel);
                break;
            }
            Ok(Err(error)) => println!("wifi: connect failed ({error:?}), retry in 10s"),
            Err(_) => println!("wifi: connect timed out, retry in 10s"),
        }
        Timer::after(Duration::from_secs(10)).await;
    }

    let (stack, mut runner) = embassy_net::new(
        interface,
        Config::dhcpv4(Default::default()),
        RESOURCES.init(StackResources::new()),
        seed,
    );
    spawner.spawn(net_status(stack).unwrap());
    spawner.spawn(mdns::mdns_task(stack).unwrap());

    // Keeps the controller alive and drives DHCP/socket processing.
    runner.run().await
}

#[embassy_executor::task]
async fn net_status(stack: embassy_net::Stack<'static>) {
    stack.wait_config_up().await;
    if let Some(config) = stack.config_v4() {
        println!(
            "wifi: ip={} gateway={:?} dns={:?}",
            config.address, config.gateway, config.dns_servers
        );
    }
    loop {
        stack.wait_config_down().await;
        println!("wifi: link lost, waiting for DHCP");
        stack.wait_config_up().await;
    }
}

async fn idle() -> ! {
    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}
