//! Serial Wi-Fi provisioning over the device USB-Serial/JTAG console.
//!
//! The firmware console (`firmware/stackchan/src/provision`) takes one command
//! per line and answers on the same port, interleaved with 1 Hz HUD and boot
//! log lines. Replies are therefore matched by prefix until a deadline.
//! `wifi set`/`wifi clear` only persist the record, so the wrapper reboots the
//! device and, for `set`, waits for the HUD's `ip=` line instead of requiring
//! an interactive `espflash monitor`.

use std::io::{self, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serialport::{ClearBuffer, SerialPort};

const BAUD: u32 = 115_200;
const READ_TIMEOUT: Duration = Duration::from_millis(150);
const REPLY_TIMEOUT: Duration = Duration::from_secs(3);
const OPEN_RETRY: Duration = Duration::from_millis(300);
/// Let `software_reset` finish before listening for boot lines, so a buffered
/// pre-reset HUD line cannot be mistaken for the new address.
const REBOOT_SETTLE: Duration = Duration::from_millis(1200);

pub fn show(port: Option<&str>) -> Result<()> {
    let path = resolve_port(port)?;
    println!("{}", command(&path, "wifi show\n", &["ssid="])?);
    Ok(())
}

pub fn set(
    port: Option<&str>,
    ssid: &str,
    password: &str,
    wait_ip: u64,
    reboot: bool,
) -> Result<()> {
    validate(ssid, password)?;
    let path = resolve_port(port)?;
    println!(
        "{}",
        command(&path, &format!("wifi set {ssid} {password}\n"), &["saved"])?
    );
    if !reboot {
        return Ok(());
    }
    send_reboot(&path)?;
    if wait_ip == 0 {
        eprintln!("device rebooting; the new credentials apply on the next boot");
        return Ok(());
    }
    match wait_for_ip(&path, Duration::from_secs(wait_ip)) {
        Ok(ip) => {
            println!("ip={ip}");
            Ok(())
        }
        Err(error) => bail!(
            "credentials saved, but the device reported no IP within {wait_ip} s ({error}); \
             check the SSID/password and the device's `wifi:` lines"
        ),
    }
}

pub fn clear(port: Option<&str>, reboot: bool) -> Result<()> {
    let path = resolve_port(port)?;
    println!("{}", command(&path, "wifi clear\n", &["cleared"])?);
    if reboot {
        send_reboot(&path)?;
    }
    Ok(())
}

fn validate(ssid: &str, password: &str) -> Result<()> {
    if ssid.is_empty() || ssid.len() > 32 {
        bail!("ssid must be 1-32 bytes");
    }
    if ssid.bytes().any(|byte| byte.is_ascii_whitespace()) {
        bail!("ssid must not contain whitespace (the serial console splits at the first space)");
    }
    if !(8..=63).contains(&password.len()) {
        bail!("password must be 8-63 bytes");
    }
    if password.bytes().any(|byte| matches!(byte, b'\r' | b'\n')) {
        bail!("password must not contain line breaks");
    }
    if password.trim() != password {
        bail!("password must not start or end with whitespace (the serial console trims it)");
    }
    Ok(())
}

/// Auto-detect the ESP32-S3 USB-Serial/JTAG port when `--port` is omitted.
fn resolve_port(explicit: Option<&str>) -> Result<String> {
    if let Some(port) = explicit {
        if !Path::new(port).exists() {
            bail!("serial port {port} does not exist");
        }
        return Ok(port.to_string());
    }

    let mut candidates: Vec<String> = std::fs::read_dir("/dev")
        .map_err(|error| anyhow!("read /dev: {error}"))?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("ttyACM") || name.starts_with("ttyUSB"))
        .map(|name| format!("/dev/{name}"))
        .collect();
    // ttyACM first (the CoreS3 native USB), then ttyUSB.
    candidates.sort_by_key(|path| (path.contains("ttyUSB"), path.clone()));
    candidates
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no USB serial device found; pass --port"))
}

fn open_port(path: &str) -> Result<Box<dyn SerialPort>> {
    let port = serialport::new(path, BAUD)
        .timeout(READ_TIMEOUT)
        .open()
        .map_err(|error| {
            anyhow!("open {path}: {error} (is espflash monitor still using the port?)")
        })?;
    // Do not touch DTR/RTS: the ESP32-S3 USB-Serial/JTAG maps them to reset
    // and boot selection, and even ordering a deassertion reset the chip.
    // A plain open (as `cat` does) leaves the running console alone.
    let _ = port.clear(ClearBuffer::Input);
    Ok(port)
}

fn command(path: &str, line: &str, ok_prefixes: &[&str]) -> Result<String> {
    let mut last: Option<anyhow::Error> = None;
    for attempt in 0..2 {
        let mut port = open_port(path)?;
        if let Err(error) = port.write_all(line.as_bytes()).and_then(|()| port.flush()) {
            last = Some(anyhow!("write serial: {error}"));
        } else {
            let deadline = Instant::now() + REPLY_TIMEOUT;
            match wait_reply(&mut *port, deadline, ok_prefixes) {
                Reply::Answer(answer) => return Ok(answer),
                Reply::Failed(message) => bail!("device: {message}"),
                Reply::Timeout => last = Some(anyhow!("no reply from the device")),
            }
        }
        if attempt == 0 {
            std::thread::sleep(OPEN_RETRY);
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("serial command failed")))
        .map_err(|error| error.context(format!("`{}` on {path}", line.trim())))
}

fn send_reboot(path: &str) -> Result<()> {
    let mut port = open_port(path)?;
    port.write_all(b"reboot\n")
        .and_then(|()| port.flush())
        .map_err(|error| anyhow!("send reboot on {path}: {error}"))?;
    drop(port);
    std::thread::sleep(REBOOT_SETTLE);
    Ok(())
}

fn wait_for_ip(path: &str, timeout: Duration) -> Result<String> {
    let deadline = Instant::now() + timeout;
    let mut last_error: Option<anyhow::Error> = None;
    while Instant::now() < deadline {
        match open_port(path) {
            Ok(mut port) => {
                let mut reader = LineReader::default();
                let mut chunk = [0u8; 256];
                while Instant::now() < deadline {
                    match port.read(&mut chunk) {
                        Ok(0) => std::thread::sleep(Duration::from_millis(20)),
                        Ok(count) => {
                            let ip = reader.feed(&chunk[..count], |line| {
                                let rest = line.strip_prefix("ip=")?;
                                let address = rest.split_ascii_whitespace().next()?;
                                (address != "none").then(|| address.to_string())
                            });
                            if let Some(ip) = ip {
                                return Ok(ip);
                            }
                        }
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                            ) => {}
                        Err(error) => {
                            last_error = Some(anyhow!("read serial: {error}"));
                            break;
                        }
                    }
                }
            }
            Err(error) => last_error = Some(error),
        }
        std::thread::sleep(OPEN_RETRY);
    }
    match last_error {
        Some(error) => Err(error),
        None => bail!("timeout"),
    }
}

enum Reply {
    Answer(String),
    Failed(String),
    Timeout,
}

fn wait_reply(port: &mut dyn SerialPort, deadline: Instant, ok_prefixes: &[&str]) -> Reply {
    let mut reader = LineReader::default();
    let mut chunk = [0u8; 256];
    while Instant::now() < deadline {
        match port.read(&mut chunk) {
            Ok(0) => std::thread::sleep(Duration::from_millis(20)),
            Ok(count) => {
                let reply = reader.feed(&chunk[..count], |line| {
                    if line.starts_with("err:") || line.starts_with("nvs: unavailable") {
                        return Some(Reply::Failed(line.to_string()));
                    }
                    if ok_prefixes.iter().any(|prefix| line.starts_with(prefix)) {
                        return Some(Reply::Answer(line.to_string()));
                    }
                    None
                });
                if let Some(reply) = reply {
                    return reply;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) => {}
            Err(_) => return Reply::Timeout,
        }
    }
    Reply::Timeout
}

/// Splits a byte stream into complete lines, buffering partial reads.
#[derive(Default)]
struct LineReader {
    pending: Vec<u8>,
}

impl LineReader {
    fn feed<T>(&mut self, chunk: &[u8], mut handle: impl FnMut(&str) -> Option<T>) -> Option<T> {
        self.pending.extend_from_slice(chunk);
        loop {
            let Some(end) = self.pending.iter().position(|&byte| byte == b'\n') else {
                // A boot log line is short; drop runaway partial data.
                if self.pending.len() > 4096 {
                    self.pending.clear();
                }
                return None;
            };
            let mut line: Vec<u8> = self.pending.drain(..=end).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let text = String::from_utf8_lossy(&line);
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            if let Some(value) = handle(text) {
                return Some(value);
            }
        }
    }
}
