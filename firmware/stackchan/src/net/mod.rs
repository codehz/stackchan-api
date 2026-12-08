//! Wi-Fi station, DHCP and the network stack.
//!
//! The controller must stay alive for the lifetime of the stack. The
//! embassy-net runner is spawned before association so DHCP DISCOVER goes out
//! the instant the link comes up, instead of after a 10 s smoltcp retry.

pub mod mdns;

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_executor::Spawner;
use embassy_futures::select::{Either, select};
use embassy_net::{Config, DhcpConfig, StackResources};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use esp_hal::peripherals::WIFI;
use esp_println::println;
use esp_radio::wifi::{
    AuthenticationMethodConfig, Config as WifiConfig, ConnectionError, DisconnectReason, Interface,
    PowerSaveMode, WifiController,
    sta::{ScanMethod, StationConfig},
};
use static_cell::StaticCell;

use crate::hud;
use crate::power;
use crate::provision::Credentials;

static RESOURCES: StaticCell<StackResources<4>> = StaticCell::new();

/// 19.5 dBm. `WifiController::new` pins TX at 5 dBm (quarter-dBm unit 20).
const TX_POWER_QDBM: i8 = 78;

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
    println!("wifi: starting radio");
    let interface = Interface::station();
    let seed = {
        let mac = interface.mac_address();
        u64::from_le_bytes([mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], 0, 0])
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
            ))
            .with_scan_method(ScanMethod::Fast),
    );

    // Block-ack aggregation is unreliable on this link/firmware: control and
    // ~600 B+ UDP frames vanish under AMPDU. The device only moves a few tens
    // of KB/s, so single frames are preferable to aggregation.
    //
    // esp-radio 1.0.0-beta.1 enables STA disconnected PM by default (IDF
    // CONFIG_ESP_WIFI_STA_DISCONNECTED_PM_ENABLE). That parks the RF between
    // scan/connect attempts and stretches association into tens of seconds.
    let controller_config = esp_radio::wifi::ControllerConfig::default()
        .with_ampdu_rx_enable(false)
        .with_ampdu_tx_enable(false)
        .with_sta_disconnected_pm(false)
        .with_initial_config(station_config);
    let mut controller = match WifiController::new(wifi, controller_config) {
        Ok(controller) => controller,
        Err(error) => {
            println!("wifi: init failed: {error:?}");
            hud::set_wifi_retry(credentials.ssid());
            idle().await
        }
    };

    // `esp_wifi_start` inside `new` resets modem sleep to the IDF default;
    // turn it off again before associating.
    disable_power_save(&mut controller);
    set_tx_power(&mut controller);

    let (stack, runner) = embassy_net::new(
        interface,
        dhcp_config(),
        RESOURCES.init(StackResources::new()),
        seed,
    );
    // Drain RX and arm DHCP before the link comes up so the first OFFER is
    // not sitting behind a 10 s discover timeout.
    spawner.spawn(network_runner(runner).unwrap());

    connect_sta(&mut controller, credentials.ssid(), "connected").await;
    let rssi = controller.rssi().unwrap_or(-128) as i16;
    let ssid = hud::Ssid::new(credentials.ssid()).expect("credentials are validated on save");

    spawner.spawn(net_status(stack, ssid, rssi).unwrap());
    spawner.spawn(mdns::mdns_task(stack).unwrap());
    crate::link::spawn(&spawner, stack);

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
                power::on_wifi_lost().await;
                connect_sta(&mut controller, credentials.ssid(), "reconnected").await;
            }
            Either::Second(sleep) => apply_power_save(&mut controller, sleep),
        }
    }
}

async fn connect_sta(controller: &mut WifiController<'_>, ssid: &[u8], action: &'static str) {
    loop {
        let started = Instant::now();
        match with_timeout(Duration::from_secs(8), controller.connect_async()).await {
            Ok(Ok(info)) => {
                println!(
                    "wifi: {action} ssid={} channel={} in {} ms",
                    info.ssid.as_str(),
                    info.channel,
                    started.elapsed().as_millis()
                );
                apply_power_save(controller, WANT_MODEM_SLEEP.load(Ordering::Relaxed));
                return;
            }
            Ok(Err(error)) => {
                let retry = retry_delay(&error);
                println!(
                    "wifi: connect failed after {} ms ({error:?}), retry in {} ms",
                    started.elapsed().as_millis(),
                    retry.as_millis()
                );
                let _ = controller.disconnect_async().await;
                hud::set_wifi_retry(ssid);
                Timer::after(retry).await;
            }
            Err(_) => {
                println!("wifi: connect timed out, retry in 1s");
                let _ = controller.disconnect_async().await;
                hud::set_wifi_retry(ssid);
                Timer::after(Duration::from_secs(1)).await;
            }
        }
    }
}

fn retry_delay(error: &ConnectionError) -> Duration {
    match error {
        ConnectionError::Failed(info)
            if matches!(
                info.reason,
                DisconnectReason::AuthenticationExpired
                    | DisconnectReason::HandshakeTimeout
                    | DisconnectReason::FourWayHandshakeTimeout
                    | DisconnectReason::AuthenticationFailed
            ) =>
        {
            // AP still holds the pre-reset association; a second handshake
            // usually succeeds immediately.
            Duration::from_millis(0)
        }
        _ => Duration::from_secs(1),
    }
}

#[embassy_executor::task]
async fn net_status(stack: embassy_net::Stack<'static>, ssid: hud::Ssid, rssi: i16) {
    loop {
        stack.wait_config_up().await;
        if let Some(config) = stack.config_v4() {
            println!(
                "wifi: ip={} gateway={:?} dns={:?} ({} ms since rtos)",
                config.address,
                config.gateway,
                config.dns_servers,
                Instant::now().as_millis()
            );
            hud::set_wifi_up(config.address.address(), ssid.as_bytes(), rssi);
        }
        stack.wait_config_down().await;
        println!("wifi: link lost, waiting for DHCP");
        hud::set_wifi_retry(ssid.as_bytes());
    }
}

async fn idle() -> ! {
    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}

/// The ESP-IDF blob resets modem sleep to its default when the interface
/// starts, so `set_power_saving` during init does not stick. With modem sleep
/// the AP buffers frames until the next DTIM: a `look` reply lands about a
/// second late and JPEG fragments get dropped. Turn it off again once the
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

fn set_tx_power(controller: &mut WifiController<'_>) {
    match controller.set_max_tx_power(TX_POWER_QDBM) {
        Ok(()) => println!("wifi: tx power {TX_POWER_QDBM} (0.25 dBm units)"),
        Err(error) => println!("wifi: tx power failed: {error:?}"),
    }
}

fn dhcp_config() -> Config {
    let mut dhcp = DhcpConfig::default();
    // smoltcp defaults: 10 s DISCOVER, 5 s REQUEST. A missed first OFFER
    // then looks like a 30 s "DHCP is slow" even when the server is fine.
    dhcp.retry_config.discover_timeout = core::time::Duration::from_millis(500).into();
    dhcp.retry_config.initial_request_timeout = core::time::Duration::from_millis(500).into();
    Config::dhcpv4(dhcp)
}
