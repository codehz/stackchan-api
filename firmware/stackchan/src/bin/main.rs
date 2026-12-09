#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]
#![deny(clippy::large_stack_frames)]

extern crate alloc;

use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use embedded_hal::delay::DelayNs;
use esp_backtrace as _;
use esp_hal::clock::CpuClock;
use esp_hal::delay::Delay;
use esp_hal::ram;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::uart::{Config as UartConfig, Uart};
use esp_hal::usb::usb_serial_jtag::UsbSerialJtag;
use esp_println::println;
use stackchan::audio;
use stackchan::bsp;
use stackchan::camera;
use stackchan::hud;
use stackchan::motion;
use stackchan::net::wifi_task;
use stackchan::provision::{Credentials, Store, cli_task};

// This creates a default app-descriptor required by the esp-idf bootloader.
// For more information see: <https://docs.espressif.com/projects/esp-idf/en/stable/esp32/api-reference/system/app_image_format.html#application-description>
esp_bootloader_esp_idf::esp_app_desc!();

#[allow(
    clippy::large_stack_frames,
    reason = "main owns the peripheral initialization and task setup"
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);
    let board = bsp::Board::from_peripherals(peripherals);

    // Internal RAM heap for the Wi-Fi driver and other DMA-visible allocations.
    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: 64 * 1024);
    esp_alloc::heap_allocator!(size: 32 * 1024);

    // 8 MB PSRAM: frame buffers and audio rings live here.
    esp_alloc::psram_allocator!(board.psram, esp_hal::psram);

    let timg0 = TimerGroup::new(board.timg0);
    esp_rtos::start(timg0.timer0, board.from_cpu_intr0);
    let mut i2c = bsp::new_i2c(board.i2c);
    let mut delay = Delay::new();
    match bsp::init_power(&mut i2c, &mut delay) {
        Ok(()) => println!("pmu: rails up, LCD reset released"),
        Err(error) => println!("pmu: init failed: {error:?}"),
    }

    // STA/DHCP on their own task while the rest of bring-up runs here.
    let mut store = match Store::open(board.flash) {
        Ok(store) => Some(store),
        Err(error) => {
            println!("nvs: unavailable ({error:?})");
            None
        }
    };
    println!();
    println!(
        "stackchan {} starting on ESP32-S3 (reset: {:?})",
        env!("CARGO_PKG_VERSION"),
        esp_hal::system::reset_reason()
    );
    let credentials: Option<Credentials> = match store.as_mut() {
        Some(store) => match store.load() {
            Ok(Some(credentials)) => {
                println!(
                    "wifi: ssid={} (stored)",
                    core::str::from_utf8(credentials.ssid()).unwrap_or("<non-UTF-8>")
                );
                Some(credentials)
            }
            Ok(None) => {
                println!("wifi: no credentials");
                None
            }
            Err(error) => {
                println!("wifi: nvs read error: {error:?}");
                None
            }
        },
        None => {
            println!("wifi: no credential store");
            None
        }
    };
    match credentials {
        Some(credentials) => {
            spawner.spawn(wifi_task(spawner, credentials, board.wifi).unwrap());
            // Cooperative executor: a timer wait actually runs the new
            // task. `yield_now` did not — radio init stayed behind LCD.
            Timer::after(Duration::from_millis(1)).await;
        }
        None => {
            hud::set_wifi_off();
            println!("wifi: idle until credentials are set");
        }
    }

    match bsp::enable_servo_power(&mut i2c, &mut delay) {
        Ok(()) => println!("py32: servo power enabled"),
        Err(error) => println!("py32: servo power failed: {error:?}"),
    }
    match camera::gc0308::init(&mut i2c, &mut delay, false) {
        Ok(()) => println!("camera: GC0308 ready"),
        Err(error) => println!("camera: init failed: {error:?}"),
    }

    match audio::setup(board.audio) {
        Ok(audio) => {
            audio::spawn(&spawner, audio);
            // Let MCLK/BCLK run before touching the ES7210.
            delay.delay_ms(30);
            match audio::init_codecs(&mut i2c, &mut delay) {
                Ok(()) => println!("audio: ES7210 + AW88298 ready"),
                Err(error) => println!("audio: codec init failed: {error:?}"),
            }
        }
        Err(error) => println!("audio: I2S setup failed: {error}"),
    }

    match bsp::init_display(board.display) {
        Ok(display) => {
            println!("lcd: ILI9342C ready");
            bsp::i2c::init(i2c).await;
            spawner.spawn(hud::hud_task(display).unwrap());
        }
        Err(error) => {
            println!("lcd: {error}");
            bsp::i2c::init(i2c).await;
        }
    }
    camera::spawn(&spawner);
    if let Err(error) = bsp::i2c::set_rgb(0, 0, 0).await {
        println!("rgb: init failed: {error:?}");
    }
    if let Err(error) = audio::set_enabled(false).await {
        println!("audio: sleep failed: {error}");
    }
    if let Err(error) = camera::set_enabled(false).await {
        println!("camera: sleep failed: {error}");
    }

    let uart = match Uart::new(
        board.servo.uart,
        UartConfig::default().with_baudrate(1_000_000),
    ) {
        Ok(uart) => uart
            .with_tx(board.servo.tx)
            .with_rx(board.servo.rx)
            .into_async(),
        Err(error) => {
            println!("motion: UART1 config failed: {error:?}");
            idle().await
        }
    };
    motion::init(uart).await;
    spawner.spawn(motion::drive_watchdog_task().unwrap());
    camera::start(board.camera, board.cpu_ctrl, board.from_cpu_intr1);

    let usb = UsbSerialJtag::new(board.usb);
    spawner.spawn(cli_task(usb, store).unwrap());

    spawner.spawn(hud::serial_status_task().unwrap());
    idle().await
}

async fn idle() -> ! {
    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}
