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

use crate::provision::store::CredentialError;

const LINE_MAX: usize = 96;

/// Serial CLI. Owns the USB-Serial/JTAG receiver and the credential store.
#[embassy_executor::task]
pub async fn cli_task(mut usb: UsbSerialJtag<'static, Blocking>, mut store: Option<Store>) -> ! {
    println!("serial: wifi show | wifi set <ssid> <password> | wifi clear | reboot");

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
                    handle_line(&line[..len], &mut store);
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

fn handle_line(bytes: &[u8], store: &mut Option<Store>) {
    let Ok(line) = core::str::from_utf8(bytes) else {
        println!("err: input is not UTF-8");
        return;
    };
    let line = line.trim();
    if line.is_empty() {
        return;
    }

    let (command, args) = match line.split_once(' ') {
        Some((command, args)) => (command, args.trim()),
        None => (line, ""),
    };

    match command {
        "wifi" => handle_wifi(args, store),
        "reboot" => {
            println!("rebooting");
            esp_hal::system::software_reset();
        }
        _ => println!("err: unknown command `{line}`"),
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
