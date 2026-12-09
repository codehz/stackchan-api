//! Status HUD on the CoreS3 LCD.
//!
//! The HUD is a read-only view of shared state. Other modules publish into
//! [`Status`]; the render task samples it at 2 Hz and also refreshes the
//! battery gauge every 2 s. Backlight stays on for 5 min until DHCP gives an
//! IPv4 address, then 30 s after the last local/remote activity (camera hot
//! path forces it on).

use core::cell::RefCell;
use core::fmt::Write as _;
use core::net::Ipv4Addr;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use critical_section::Mutex;
use embassy_futures::select::select;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::mono_font::ascii::FONT_6X10;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use embedded_graphics::text::Text;
use esp_println::println;

use crate::bsp::LcdDisplay;

const REFRESH_MS: u64 = 500;
const BATTERY_EVERY_FRAMES: u32 = 4;
/// Screen-off idle: no render loop, one battery refresh per wait.
const IDLE_WAIT_MS: u64 = 30_000;
const SCREEN_IDLE_MS: u64 = 30_000;
const SCREEN_NO_IP_IDLE_MS: u64 = 300_000;
const LINE_X: i32 = 8;
const LINE_BASE_Y: i32 = 24;
const LINE_STEP: i32 = 28;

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
    pub battery_percent: Option<u8>,
    pub battery_mv: Option<u16>,
    pub camera_ok: Option<bool>,
    pub mic_ok: Option<bool>,
    pub link: bool,
    pub camera_power: bool,
    pub audio_power: bool,
    pub screen_on: bool,
    pub servos: bool,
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
            battery_percent: None,
            battery_mv: None,
            camera_ok: None,
            mic_ok: None,
            link: false,
            camera_power: false,
            audio_power: false,
            screen_on: true,
            servos: true,
        }
    }
}

static STATUS: Mutex<RefCell<Status>> = Mutex::new(RefCell::new(Status::new()));

static LAST_ACTIVITY_MS: AtomicU32 = AtomicU32::new(0);
/// Wakes the HUD task out of its screen-off wait (activity or camera).
static WAKE: Signal<CriticalSectionRawMutex, ()> = Signal::new();

fn now_ms() -> u32 {
    Instant::now().as_millis() as u32
}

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
    activity();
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

pub fn set_camera(ok: bool) {
    update(|status| status.camera_ok = Some(ok));
}

pub fn set_mic(ok: bool) {
    update(|status| status.mic_ok = Some(ok));
}

pub fn set_link(up: bool) {
    update(|status| status.link = up);
}

pub fn activity() {
    LAST_ACTIVITY_MS.store(now_ms(), Ordering::Relaxed);
    WAKE.signal(());
}

pub fn set_camera_power(on: bool) {
    if on {
        LAST_ACTIVITY_MS.store(now_ms(), Ordering::Relaxed);
        WAKE.signal(());
    }
    update(|status| status.camera_power = on);
}

pub fn set_audio_power(on: bool) {
    update(|status| status.audio_power = on);
}

pub fn set_servos(on: bool) {
    update(|status| status.servos = on);
}

#[embassy_executor::task]
pub async fn hud_task(mut display: LcdDisplay) -> ! {
    LAST_ACTIVITY_MS.store(now_ms(), Ordering::Relaxed);
    let mut frame = 0u32;
    let mut last = [LcdLine::new(); 5];
    let mut screen_cleared = false;
    loop {
        if snapshot().screen_on {
            if frame.is_multiple_of(BATTERY_EVERY_FRAMES) {
                refresh_battery(frame == 0).await;
            }
            apply_backlight().await;
            let status = snapshot();
            if status.screen_on {
                render(&mut display, &status, &mut last, &mut screen_cleared);
            } else {
                screen_cleared = false;
            }
            frame = frame.wrapping_add(1);
            Timer::after(Duration::from_millis(REFRESH_MS)).await;
        } else {
            // No SPI and no 2 Hz timer while dark. `hud::activity()` or the
            // camera pokes `WAKE`; the timeout only refreshes the gauge.
            let _ = select(
                WAKE.wait(),
                Timer::after(Duration::from_millis(IDLE_WAIT_MS)),
            )
            .await;
            apply_backlight().await;
            refresh_battery(false).await;
            let status = snapshot();
            if status.screen_on {
                render(&mut display, &status, &mut last, &mut screen_cleared);
            } else {
                screen_cleared = false;
            }
            frame = 0;
        }
    }
}

async fn refresh_battery(log: bool) {
    match crate::bsp::i2c::battery().await {
        Ok((percent, millivolts)) => {
            if log {
                println!("pmu: battery {percent}% {millivolts}mV");
            }
            set_battery(percent, millivolts);
        }
        Err(error) => println!("pmu: battery read failed: {error:?}"),
    }
}

async fn apply_backlight() {
    let status = snapshot();
    let idle_ms = now_ms().wrapping_sub(LAST_ACTIVITY_MS.load(Ordering::Relaxed));
    let idle_limit_ms = if status.ip.is_none() {
        SCREEN_NO_IP_IDLE_MS
    } else {
        SCREEN_IDLE_MS
    };
    let want_on = status.camera_power || idle_ms < idle_limit_ms as u32;
    if want_on == status.screen_on {
        return;
    }
    match crate::bsp::i2c::set_backlight(want_on).await {
        Ok(()) => update(|status| status.screen_on = want_on),
        Err(error) => println!("lcd: backlight {error:?}"),
    }
}

/// One-line status on the USB serial port, matching the HUD source.
#[embassy_executor::task]
pub async fn serial_status_task() -> ! {
    loop {
        let status = snapshot();
        let mut line = SerialLine::new();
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
        if let Some(percent) = status.battery_percent {
            let _ = write!(&mut line, " batt={percent}%");
        }
        println!("{}", line.as_str());
        Timer::after(Duration::from_secs(1)).await;
    }
}

fn render(
    display: &mut LcdDisplay,
    status: &Status,
    last: &mut [LcdLine; 5],
    screen_cleared: &mut bool,
) {
    static DRAW_FAILED_LOGGED: AtomicBool = AtomicBool::new(false);

    let mut lines = [
        LcdLine::new(),
        LcdLine::new(),
        LcdLine::new(),
        LcdLine::new(),
        LcdLine::new(),
    ];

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

    match status.battery_percent {
        Some(percent) => {
            let _ = write!(lines[3], "batt {percent}%");
        }
        None => {
            let _ = write!(lines[3], "batt --");
        }
    }

    let _ = write!(
        lines[4],
        "cam {} mic {}{}",
        flag(status.camera_ok),
        flag(status.mic_ok),
        if status.link { " link" } else { "" }
    );

    if !*screen_cleared {
        if display.clear(Rgb565::BLACK).is_err()
            && !DRAW_FAILED_LOGGED.swap(true, Ordering::Relaxed)
        {
            println!("lcd: drawing failed");
        }
        *screen_cleared = true;
        draw_lines(display, &lines);
        *last = lines;
        return;
    }

    if lines == *last {
        return;
    }

    let mut y = LINE_BASE_Y;
    for (line, prev) in lines.iter().zip(last.iter()) {
        if line != prev {
            erase_line(display, y);
            draw_line(display, line, y);
        }
        y += LINE_STEP;
    }
    *last = lines;
}

fn draw_lines(display: &mut LcdDisplay, lines: &[LcdLine; 5]) {
    let mut y = LINE_BASE_Y;
    for line in lines {
        draw_line(display, line, y);
        y += LINE_STEP;
    }
}

fn draw_line(display: &mut LcdDisplay, line: &LcdLine, baseline_y: i32) {
    let style = MonoTextStyle::new(&FONT_6X10, Rgb565::WHITE);
    let _ = Text::new(line.as_str(), Point::new(LINE_X, baseline_y), style).draw(display);
}

fn erase_line(display: &mut LcdDisplay, baseline_y: i32) {
    let top = baseline_y - FONT_6X10.baseline as i32;
    let area = Rectangle::new(
        Point::new(0, top),
        Size::new(display.size().width, FONT_6X10.character_size.height),
    );
    let _ = display.fill_solid(&area, Rgb565::BLACK);
}

fn flag(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "ok",
        Some(false) => "fail",
        None => "--",
    }
}

/// LCD line: 320 px at 6 px per glyph, with margin.
const LCD_LINE_LEN: usize = 48;
/// Serial status line: must hold `ip=… yaw=… pitch=… spinning=… batt=…`.
const SERIAL_LINE_LEN: usize = 96;

#[derive(Clone, Copy, PartialEq)]
struct Line<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

type LcdLine = Line<LCD_LINE_LEN>;
type SerialLine = Line<SERIAL_LINE_LEN>;

impl<const N: usize> Line<N> {
    const fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> core::fmt::Write for Line<N> {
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
