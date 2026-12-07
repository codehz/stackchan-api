//! Status HUD on the CoreS3 LCD.
//!
//! The HUD is a read-only view of shared state. Other modules publish into
//! [`Status`]; the render task samples it at 2 Hz and also refreshes the
//! battery gauge every 2 s.

use core::cell::RefCell;
use core::fmt::Write as _;
use core::net::Ipv4Addr;
use core::sync::atomic::{AtomicBool, Ordering};

use critical_section::Mutex;
use embassy_time::{Duration, Instant, Timer};
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::mono_font::ascii::FONT_6X10;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::text::Text;
use esp_println::println;

use crate::bsp::{BoardI2c, LcdDisplay, battery_mv, battery_percent};

const REFRESH_MS: u64 = 500;
const BATTERY_EVERY_FRAMES: u32 = 4;

#[derive(Clone, Copy)]
pub struct Ssid {
    bytes: [u8; 32],
    len: u8,
}

impl Ssid {
    pub fn new(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > 32 {
            return None;
        }
        let mut ssid = Self {
            bytes: [0; 32],
            len: bytes.len() as u8,
        };
        ssid.bytes[..bytes.len()].copy_from_slice(bytes);
        Some(ssid)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(self.as_bytes()).unwrap_or("<non-UTF-8>")
    }
}

#[derive(Clone, Copy)]
pub struct Status {
    pub wifi_enabled: bool,
    pub ssid: Option<Ssid>,
    pub ip: Option<Ipv4Addr>,
    pub rssi: Option<i16>,
    pub yaw_deg: Option<f32>,
    pub pitch_deg: Option<f32>,
    pub spinning: bool,
    pub lock_deadline_ms: Option<u64>,
    pub battery_percent: Option<u8>,
    pub battery_mv: Option<u16>,
    pub camera_ok: Option<bool>,
    pub mic_ok: Option<bool>,
}

impl Status {
    const fn new() -> Self {
        Self {
            wifi_enabled: false,
            ssid: None,
            ip: None,
            rssi: None,
            yaw_deg: None,
            pitch_deg: None,
            spinning: false,
            lock_deadline_ms: None,
            battery_percent: None,
            battery_mv: None,
            camera_ok: None,
            mic_ok: None,
        }
    }
}

static STATUS: Mutex<RefCell<Status>> = Mutex::new(RefCell::new(Status::new()));

fn update(apply: impl FnOnce(&mut Status)) {
    critical_section::with(|cs| apply(&mut STATUS.borrow_ref_mut(cs)));
}

pub fn snapshot() -> Status {
    critical_section::with(|cs| *STATUS.borrow_ref(cs))
}

pub fn set_wifi_off() {
    update(|status| {
        status.wifi_enabled = false;
        status.ssid = None;
        status.ip = None;
        status.rssi = None;
    });
}

pub fn set_wifi_retry(ssid: &[u8]) {
    update(|status| {
        status.wifi_enabled = true;
        status.ssid = Ssid::new(ssid);
        status.ip = None;
        status.rssi = None;
    });
}

pub fn set_wifi_up(ip: Ipv4Addr, ssid: &[u8], rssi: i16) {
    update(|status| {
        status.wifi_enabled = true;
        status.ssid = Ssid::new(ssid);
        status.ip = Some(ip);
        status.rssi = Some(rssi);
    });
}

pub fn set_battery(percent: u8, millivolts: u16) {
    update(|status| {
        status.battery_percent = Some(percent);
        status.battery_mv = Some(millivolts);
    });
}

pub fn set_pose(yaw_deg: f32, pitch_deg: f32, spinning: bool) {
    update(|status| {
        status.yaw_deg = Some(yaw_deg);
        status.pitch_deg = Some(pitch_deg);
        status.spinning = spinning;
    });
}

pub fn set_lock_deadline(deadline_ms: Option<u64>) {
    update(|status| status.lock_deadline_ms = deadline_ms);
}

pub fn lock_remaining_ms() -> Option<u32> {
    let deadline = snapshot().lock_deadline_ms?;
    let now = Instant::now().as_millis();
    deadline
        .checked_sub(now)
        .filter(|remaining| *remaining > 0)
        .map(|remaining| remaining as u32)
}

pub fn set_camera(ok: bool) {
    update(|status| status.camera_ok = Some(ok));
}

pub fn set_mic(ok: bool) {
    update(|status| status.mic_ok = Some(ok));
}

#[embassy_executor::task]
pub async fn hud_task(mut display: LcdDisplay, mut i2c: BoardI2c) -> ! {
    let mut frame = 0u32;
    loop {
        if frame.is_multiple_of(BATTERY_EVERY_FRAMES) {
            let percent = battery_percent(&mut i2c);
            let millivolts = battery_mv(&mut i2c).unwrap_or(0);
            match percent {
                Ok(percent) => {
                    if frame == 0 {
                        println!("pmu: battery {percent}% {millivolts}mV");
                    }
                    set_battery(percent, millivolts);
                }
                Err(error) => println!("pmu: battery read failed: {error:?}"),
            }
        }
        render(&mut display, &snapshot());
        frame = frame.wrapping_add(1);
        Timer::after(Duration::from_millis(REFRESH_MS)).await;
    }
}

/// One-line status on the USB serial port, matching the HUD source.
#[embassy_executor::task]
pub async fn serial_status_task() -> ! {
    loop {
        let status = snapshot();
        let mut line = Line::new();
        match status.ip {
            Some(ip) => {
                let _ = write!(&mut line, "ip={ip}");
            }
            None => {
                let _ = write!(&mut line, "ip=none");
            }
        }
        match (status.yaw_deg, status.pitch_deg) {
            (Some(yaw), Some(pitch)) => {
                let _ = write!(
                    &mut line,
                    " yaw={yaw:.1} pitch={pitch:.1} spinning={}",
                    status.spinning
                );
            }
            _ => {
                let _ = write!(&mut line, " yaw=-- pitch=--");
            }
        }
        match lock_remaining_ms() {
            Some(remaining) => {
                let _ = write!(&mut line, " lock={:.1}s", remaining as f32 / 1000.0);
            }
            None => {
                let _ = write!(&mut line, " lock=free");
            }
        }
        if let Some(percent) = status.battery_percent {
            let _ = write!(&mut line, " batt={percent}%");
        }
        println!("{}", line.as_str());
        Timer::after(Duration::from_secs(1)).await;
    }
}

fn render(display: &mut LcdDisplay, status: &Status) {
    static DRAW_FAILED_LOGGED: AtomicBool = AtomicBool::new(false);
    if display.clear(Rgb565::BLACK).is_err() && !DRAW_FAILED_LOGGED.swap(true, Ordering::Relaxed) {
        println!("lcd: drawing failed");
    }

    let mut lines = [Line::new(), Line::new(), Line::new(), Line::new(), Line::new(), Line::new()];

    match status.ip {
        Some(ip) => {
            let _ = write!(lines[0], "stackchan {ip}");
        }
        None => {
            let _ = write!(lines[0], "stackchan no-ip");
        }
    }

    match (status.wifi_enabled, status.ssid) {
        (false, _) => {
            let _ = write!(lines[1], "wifi: off");
        }
        (true, Some(ssid)) => match status.rssi {
            Some(rssi) => {
                let _ = write!(lines[1], "{} {rssi}dBm", ssid.as_str());
            }
            None => {
                let _ = write!(lines[1], "wifi: retry");
            }
        },
        (true, None) => {
            let _ = write!(lines[1], "wifi: retry");
        }
    }

    match (status.yaw_deg, status.pitch_deg) {
        (Some(yaw), Some(pitch)) => {
            let _ = write!(
                lines[2],
                "yaw {yaw:.1} pitch {pitch:.1}{}",
                if status.spinning { " SPIN" } else { "" }
            );
        }
        _ => {
            let _ = write!(lines[2], "pose --");
        }
    }

    match lock_remaining_ms() {
        Some(remaining) => {
            let _ = write!(lines[3], "lock {:.1}s", remaining as f32 / 1000.0);
        }
        None => {
            let _ = write!(lines[3], "lock free");
        }
    }

    match status.battery_percent {
        Some(percent) => {
            let _ = write!(lines[4], "batt {percent}%");
        }
        None => {
            let _ = write!(lines[4], "batt --");
        }
    }

    let _ = write!(
        lines[5],
        "cam {} mic {}",
        flag(status.camera_ok),
        flag(status.mic_ok)
    );

    let style = MonoTextStyle::new(&FONT_6X10, Rgb565::WHITE);
    let mut y = 24;
    for line in &lines {
        let _ = Text::new(line.as_str(), Point::new(8, y), style).draw(display);
        y += 28;
    }
}

fn flag(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "ok",
        Some(false) => "fail",
        None => "--",
    }
}

struct Line {
    bytes: [u8; 48],
    len: usize,
}

impl Line {
    const fn new() -> Self {
        Self {
            bytes: [0; 48],
            len: 0,
        }
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

impl core::fmt::Write for Line {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let end = self.len + text.len();
        if end > self.bytes.len() {
            return Err(core::fmt::Error);
        }
        self.bytes[self.len..end].copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}
