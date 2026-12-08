//! Wi-Fi station, DHCP and the network stack.
//!
//! The controller and the interface live in one task: the controller must stay
//! alive for the lifetime of the stack, and the embassy-net runner is polled in
//! the same task after the initial association.

pub mod mdns;

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_executor::Spawner;
use embassy_futures::select::{Either, select};
use embassy_net::{Config, StackResources};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer, with_timeout};
use esp_hal::peripherals::WIFI;
use esp_println::println;
use esp_radio::wifi::{
    AuthenticationMethodConfig, Config as WifiConfig, Interface, PowerSaveMode, WifiController,
    sta::StationConfig,
};
use static_cell::StaticCell;

use crate::hud;
use crate::provision::Credentials;
use crate::{audio, motion};

static RESOURCES: StaticCell<StackResources<8>> = StaticCell::new();

static MODEM_SLEEP: Signal<CriticalSectionRawMutex, bool> = Signal::new();
static WANT_MODEM_SLEEP: AtomicBool = AtomicBool::new(false);

pub fn set_modem_sleep(on: bool) {
    WANT_MODEM_SLEEP.store(on, Ordering::Relaxed);
    MODEM_SLEEP.signal(on);
}

/// Polls the embassy-net runner so the stack keeps working after the initial
/// association (and across reconnects).
#[embassy_executor::task]
async fn network_runner(mut runner: embassy_net::Runner<'static, Interface>) {
    runner.run().await
}

/// Connects the station and then runs the network stack forever.
#[embassy_executor::task]
pub async fn wifi_task(spawner: Spawner, credentials: Credentials, wifi: WIFI<'static>) -> ! {
    let interface = Interface::station();
    let seed = {
        let mac = interface.mac_address();
        u64::from_le_bytes([mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], 0, 0])
    };

    // Block-ack aggregation is unreliable on this link/firmware: frames
    // larger than ~600 B vanish, and TCP data sent right after the handshake
    // stalls for seconds. The device only moves a few tens of KB/s, so single
    // frames are preferable to aggregation.
    let controller_config = esp_radio::wifi::ControllerConfig::default()
        .with_ampdu_rx_enable(false)
        .with_ampdu_tx_enable(false);
    let mut controller = match WifiController::new(wifi, controller_config) {
        Ok(controller) => controller,
        Err(error) => {
            println!("wifi: init failed: {error:?}");
            hud::set_wifi_retry(credentials.ssid());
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
        hud::set_wifi_retry(credentials.ssid());
        idle().await
    }
    // `set_config` starts the interface, which is when the IDF blob resets
    // modem sleep to its default; turn it off again before associating.
    disable_power_save(&mut controller);

    loop {
        match with_timeout(Duration::from_secs(15), controller.connect_async()).await {
            Ok(Ok(info)) => {
                println!(
                    "wifi: connected ssid={} channel={}",
                    info.ssid.as_str(),
                    info.channel
                );
                disable_power_save(&mut controller);
                break;
            }
            Ok(Err(error)) => println!("wifi: connect failed ({error:?}), retry in 10s"),
            Err(_) => println!("wifi: connect timed out, retry in 10s"),
        }
        let _ = controller.disconnect_async().await;
        hud::set_wifi_retry(credentials.ssid());
        Timer::after(Duration::from_secs(10)).await;
    }
    let rssi = controller.rssi().unwrap_or(-128) as i16;
    let ssid = hud::Ssid::new(credentials.ssid()).expect("credentials are validated on save");

    let (stack, runner) = embassy_net::new(
        interface,
        Config::dhcpv4(Default::default()),
        RESOURCES.init(StackResources::new()),
        seed,
    );
    spawner.spawn(net_status(stack, ssid, rssi).unwrap());
    spawner.spawn(mdns::mdns_task(stack).unwrap());
    crate::link::spawn(&spawner, stack);
    spawner.spawn(network_runner(runner).unwrap());

    // The controller must outlive the stack; supervise deauths so a dropped
    // link does not leave the device off the air until the next reset.
    loop {
        match select(controller.wait_for_disconnect_async(), MODEM_SLEEP.wait()).await {
            Either::First(result) => {
                match result {
                    Ok(info) => println!("wifi: disconnected ({info:?}), reconnecting"),
                    Err(error) => println!("wifi: wait_for_disconnect failed: {error:?}"),
                }
                hud::set_wifi_retry(credentials.ssid());
                let _ = motion::stop().await;
                audio::force_ptt_off();
                crate::power::on_wifi_lost().await;
                loop {
                    match with_timeout(Duration::from_secs(15), controller.connect_async()).await {
                        Ok(Ok(info)) => {
                            println!(
                                "wifi: reconnected ssid={} channel={}",
                                info.ssid.as_str(),
                                info.channel
                            );
                            apply_power_save(
                                &mut controller,
                                WANT_MODEM_SLEEP.load(Ordering::Relaxed),
                            );
                            break;
                        }
                        Ok(Err(error)) => {
                            println!("wifi: reconnect failed ({error:?}), retry in 10s")
                        }
                        Err(_) => println!("wifi: reconnect timed out, retry in 10s"),
                    }
                    let _ = controller.disconnect_async().await;
                    hud::set_wifi_retry(credentials.ssid());
                    Timer::after(Duration::from_secs(10)).await;
                }
            }
            Either::Second(sleep) => apply_power_save(&mut controller, sleep),
        }
    }
}

#[embassy_executor::task]
async fn net_status(stack: embassy_net::Stack<'static>, ssid: hud::Ssid, rssi: i16) {
    stack.wait_config_up().await;
    if let Some(config) = stack.config_v4() {
        println!(
            "wifi: ip={} gateway={:?} dns={:?}",
            config.address, config.gateway, config.dns_servers
        );
        hud::set_wifi_up(config.address.address(), ssid.as_bytes(), rssi);
    }
    loop {
        stack.wait_config_down().await;
        println!("wifi: link lost, waiting for DHCP");
        hud::set_wifi_retry(ssid.as_bytes());
        stack.wait_config_up().await;
    }
}

async fn idle() -> ! {
    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}

/// The ESP-IDF blob resets modem sleep to its default when the interface
/// starts, so `set_power_saving` during init does not stick. With modem sleep
/// the AP buffers frames until the next DTIM: HTTP requests arrive about a
/// second late and bulk TCP frames get dropped. Turn it off again once the
/// station is up; Wi-Fi still idles, it just stays reachable.
fn apply_power_save(controller: &mut WifiController<'_>, sleep: bool) {
    if sleep {
        match controller.set_power_saving(PowerSaveMode::Minimum) {
            Ok(()) => println!("wifi: modem sleep on"),
            Err(error) => println!("wifi: modem sleep enable failed: {error:?}"),
        }
    } else {
        disable_power_save(controller);
    }
}

fn disable_power_save(controller: &mut WifiController<'_>) {
    match controller.set_power_saving(PowerSaveMode::None) {
        Ok(()) => println!("wifi: modem sleep off"),
        Err(error) => println!("wifi: modem sleep disable failed: {error:?}"),
    }
}
