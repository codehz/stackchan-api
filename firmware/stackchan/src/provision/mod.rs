//! Serial provisioning: Wi-Fi credentials persisted in the `nvs` flash partition.
//!
//! The line protocol is deliberately plain: one command per line, no echo, no
//! password prompt. `wifi set` only stores the credentials; the station is
//! started on the next boot.

mod store;

pub use store::{Credentials, Store};

use embassy_time::{Duration, Timer};
use esp_hal::Blocking;
use esp_hal::usb::usb_serial_jtag::UsbSerialJtag;
use esp_println::println;

use crate::camera;
use crate::hud;
use crate::motion;
use crate::provision::store::CredentialError;

const LINE_MAX: usize = 96;

/// Serial CLI. Owns the USB-Serial/JTAG receiver and the credential store.
#[embassy_executor::task]
pub async fn cli_task(mut usb: UsbSerialJtag<'static, Blocking>, mut store: Option<Store>) -> ! {
    println!(
        "serial: wifi show|set|clear, camera sleep|size qvga|vga|test [qvga|vga]|still, servo read|cycle [ms], look <yaw> <pitch> [speed], spin <yaw_vel> [pitch_vel], stop, home, pose, reboot"
    );

    let mut line = [0u8; LINE_MAX];
    let mut len = 0;
    loop {
        let byte = loop {
            match usb.read_byte() {
                Ok(byte) => break byte,
                Err(nb::Error::WouldBlock) => Timer::after(Duration::from_millis(20)).await,
                Err(nb::Error::Other(never)) => match never {},
            }
        };

        match byte {
            b'\r' | b'\n' => {
                if len > 0 {
                    handle_line(&line[..len], &mut store).await;
                    len = 0;
                }
            }
            0x08 | 0x7f => len = len.saturating_sub(1),
            byte if len < LINE_MAX => {
                line[len] = byte;
                len += 1;
            }
            _ => {}
        }
    }
}

async fn handle_line(bytes: &[u8], store: &mut Option<Store>) {
    let Ok(line) = core::str::from_utf8(bytes) else {
        println!("err: input is not UTF-8");
        return;
    };
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    hud::activity();

    let (command, args) = match line.split_once(' ') {
        Some((command, args)) => (command, args.trim()),
        None => (line, ""),
    };

    match command {
        "wifi" => handle_wifi(args, store),
        "camera" => handle_camera(args).await,
        "servo" => handle_servo(args).await,
        "look" => handle_look(args).await,
        "spin" => handle_spin(args).await,
        "stop" => report_pose(motion::stop().await),
        "home" => report_pose(motion::home().await),
        "pose" => report_pose(motion::refresh_pose().await),
        "reboot" => {
            println!("rebooting");
            esp_hal::system::software_reset();
        }
        _ => println!("err: unknown command `{line}`"),
    }
}

async fn handle_camera(args: &str) {
    let mut words = args.split_ascii_whitespace();
    match (words.next(), words.next()) {
        (Some("sleep"), None) => match camera::set_enabled(false).await {
            Ok(()) => println!("camera: parked"),
            Err(error) => println!("err: camera {error}"),
        },
        (Some("size"), value) => {
            let Some(size) = parse_size(value) else {
                println!("err: usage: camera size qvga|vga");
                return;
            };
            let _ = camera::set_enabled(false).await;
            camera::set_size(size);
            println!(
                "camera: size {size:?} {}x{} (parked, test or media to apply)",
                size.width(),
                size.height()
            );
        }
        (Some("still"), None) => {
            if !camera::wanted()
                && let Err(error) = camera::set_enabled(true).await
            {
                println!("err: camera {error}");
                return;
            }
            let started = embassy_time::Instant::now();
            match camera::capture_still().await {
                Ok(()) => match camera::latest() {
                    Some((seq, jpeg)) => println!(
                        "camera: still frame after {} ms seq={seq} jpeg={}B",
                        started.elapsed().as_millis(),
                        jpeg.len()
                    ),
                    None => println!("camera: still frame missing"),
                },
                Err(error) => println!("err: camera {error}"),
            }
        }
        (Some("test"), value) => {
            let size = match value {
                None => camera::size(),
                Some(value) => match parse_size(Some(value)) {
                    Some(size) => size,
                    None => {
                        println!("err: usage: camera test [qvga|vga]");
                        return;
                    }
                },
            };
            let _ = camera::set_enabled(false).await;
            camera::set_size(size);
            Timer::after(Duration::from_millis(1000)).await;
            camera::clear_latest();
            let started = embassy_time::Instant::now();
            match camera::set_enabled(true).await {
                Ok(()) => {
                    let deadline = started + Duration::from_secs(10);
                    while camera::latest().is_none() && embassy_time::Instant::now() < deadline {
                        Timer::after(Duration::from_millis(1)).await;
                    }
                    match camera::latest() {
                        Some((seq, jpeg)) => println!(
                            "camera: first frame after {} ms seq={seq} jpeg={}B {}x{}",
                            started.elapsed().as_millis(),
                            jpeg.len(),
                            size.width(),
                            size.height()
                        ),
                        None => println!("camera: first frame timeout after 10000 ms"),
                    }
                }
                Err(error) => println!("err: camera {error}"),
            }
        }
        _ => println!("err: usage: camera sleep|size qvga|vga|test [qvga|vga]|still"),
    }
}

fn parse_size(value: Option<&str>) -> Option<camera::Size> {
    match value {
        Some("qvga") => Some(camera::Size::Qvga),
        Some("vga") => Some(camera::Size::Vga),
        _ => None,
    }
}

async fn handle_servo(args: &str) {
    let mut args = args.split_ascii_whitespace();
    match args.next() {
        Some("read") => match motion::probe_read().await {
            Ok(()) => {}
            Err(error) => println!("err: servo {error:?}"),
        },
        Some("cycle") => {
            let down_ms = args
                .next()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(500)
                .min(10_000);
            match motion::probe_power_cycle(down_ms).await {
                Ok(()) => println!("servo: cycle ok"),
                Err(error) => println!("err: servo {error:?}"),
            }
        }
        _ => println!("err: usage: servo read|cycle [down_ms]"),
    }
}

async fn handle_look(args: &str) {
    let mut args = args.split_ascii_whitespace();
    let yaw = args.next().and_then(|value| value.parse::<f32>().ok());
    let pitch = args.next().and_then(|value| value.parse::<f32>().ok());
    let speed = args
        .next()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(500);

    match (yaw, pitch) {
        (Some(yaw), Some(pitch)) => report_pose(motion::look(yaw, pitch, speed).await),
        _ => println!("err: usage: look <yaw_deg> <pitch_deg> [speed]"),
    }
}

async fn handle_spin(args: &str) {
    let mut args = args.split_ascii_whitespace();
    let Some(yaw_vel) = args.next().and_then(|value| value.parse::<i16>().ok()) else {
        println!("err: usage: spin <yaw_vel -1000..1000> [pitch_vel -1000..1000]");
        return;
    };
    let pitch_vel = args
        .next()
        .and_then(|value| value.parse::<i16>().ok())
        .unwrap_or(0);

    match motion::spin(yaw_vel, pitch_vel).await {
        Ok(()) => println!("spinning yaw={yaw_vel} pitch={pitch_vel}"),
        Err(error) => println!("err: motion {error:?}"),
    }
}

fn report_pose(result: Result<motion::Pose, motion::MotionError>) {
    match result {
        Ok(pose) => println!(
            "pose yaw={:.1} pitch={:.1} spinning={}",
            pose.yaw_deg, pose.pitch_deg, pose.spinning
        ),
        Err(error) => println!("err: motion {error:?}"),
    }
}

fn handle_wifi(args: &str, store: &mut Option<Store>) {
    let (subcommand, args) = match args.split_once(' ') {
        Some((subcommand, args)) => (subcommand, args.trim()),
        None => (args, ""),
    };

    match subcommand {
        "show" => print_credentials(store),
        "set" => set_credentials(args, store),
        "clear" => clear_credentials(store),
        "" => println!("err: wifi show | wifi set <ssid> <password> | wifi clear"),
        other => println!("err: unknown wifi command `{other}`"),
    }
}

fn print_credentials(store: &mut Option<Store>) {
    let Some(store) = store.as_mut() else {
        println!("nvs: unavailable");
        return;
    };
    match store.load() {
        Ok(Some(credentials)) => println!(
            "ssid={} pass={}",
            display_bytes(credentials.ssid()),
            if credentials.password().is_empty() {
                "unset"
            } else {
                "set"
            }
        ),
        Ok(None) => println!("ssid=<none>"),
        Err(error) => println!("err: nvs read failed: {error:?}"),
    }
}

fn set_credentials(args: &str, store: &mut Option<Store>) {
    let Some((ssid, password)) = args.split_once(' ') else {
        println!("err: usage: wifi set <ssid> <password>");
        return;
    };
    let password = password.trim();

    let credentials = match Credentials::new(ssid.as_bytes(), password.as_bytes()) {
        Ok(credentials) => credentials,
        Err(CredentialError::InvalidLength) => {
            println!("err: ssid 1-32 bytes, password 8-63 bytes");
            return;
        }
    };

    let Some(store) = store.as_mut() else {
        println!("err: nvs unavailable, nothing saved");
        return;
    };
    match store.save(&credentials) {
        Ok(()) => println!("saved; reboot to apply"),
        Err(error) => println!("err: nvs write failed: {error:?}"),
    }
}

fn clear_credentials(store: &mut Option<Store>) {
    let Some(store) = store.as_mut() else {
        println!("err: nvs unavailable");
        return;
    };
    match store.clear() {
        Ok(()) => println!("cleared; reboot to apply"),
        Err(error) => println!("err: nvs erase failed: {error:?}"),
    }
}

fn display_bytes(bytes: &[u8]) -> impl core::fmt::Display {
    struct DisplayBytes<'a>(&'a [u8]);
    impl core::fmt::Display for DisplayBytes<'_> {
        fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            match core::str::from_utf8(self.0) {
                Ok(text) => formatter.write_str(text),
                Err(_) => formatter.write_str("<non-UTF-8>"),
            }
        }
    }
    DisplayBytes(bytes)
}
