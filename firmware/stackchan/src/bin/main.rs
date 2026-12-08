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

    // Internal RAM heap for the Wi-Fi driver and other DMA-visible allocations.
    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: 64 * 1024);
    esp_alloc::heap_allocator!(size: 32 * 1024);

    // 8 MB PSRAM: frame buffers and audio rings live here.
    esp_alloc::psram_allocator!(peripherals.PSRAM, esp_hal::psram);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, peripherals.FROM_CPU_INTR0);

    let mut i2c = bsp::new_i2c(peripherals.I2C0, peripherals.GPIO12, peripherals.GPIO11);
    let mut delay = Delay::new();
    match bsp::init_power(&mut i2c, &mut delay) {
        Ok(()) => println!("pmu: rails up, LCD reset released"),
        Err(error) => println!("pmu: init failed: {error:?}"),
    }
    match bsp::enable_servo_power(&mut i2c, &mut delay) {
        Ok(()) => println!("py32: servo power enabled"),
        Err(error) => println!("py32: servo power failed: {error:?}"),
    }
    match camera::gc0308::init(&mut i2c, &mut delay) {
        Ok(()) => println!("camera: GC0308 ready"),
        Err(error) => println!("camera: init failed: {error:?}"),
    }

    match audio::setup(
        peripherals.I2S0,
        peripherals.DMA_CH0,
        peripherals.GPIO0,
        peripherals.GPIO34,
        peripherals.GPIO33,
        peripherals.GPIO14,
        peripherals.GPIO13,
    ) {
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

    match bsp::init_display(
        peripherals.SPI2,
        peripherals.GPIO36,
        peripherals.GPIO37,
        peripherals.GPIO3,
        peripherals.GPIO35,
    ) {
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
        peripherals.UART1,
        UartConfig::default().with_baudrate(1_000_000),
    ) {
        Ok(uart) => uart
            .with_tx(peripherals.GPIO6)
            .with_rx(peripherals.GPIO7)
            .into_async(),
        Err(error) => {
            println!("motion: UART1 config failed: {error:?}");
            idle().await
        }
    };
    motion::init(uart).await;
    spawner.spawn(motion::spin_watchdog_task().unwrap());
    camera::start(
        camera::CameraPeripherals {
            lcd_cam: peripherals.LCD_CAM,
            dma: peripherals.DMA_CH1,
            pclk: peripherals.GPIO45,
            href: peripherals.GPIO38,
            vsync: peripherals.GPIO46,
            d0: peripherals.GPIO39,
            d1: peripherals.GPIO40,
            d2: peripherals.GPIO41,
            d3: peripherals.GPIO42,
            d4: peripherals.GPIO15,
            d5: peripherals.GPIO16,
            d6: peripherals.GPIO48,
            d7: peripherals.GPIO47,
        },
        peripherals.CPU_CTRL,
        peripherals.FROM_CPU_INTR1,
    );

    let mut store = match Store::open(peripherals.FLASH) {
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

    let usb = UsbSerialJtag::new(peripherals.USB_DEVICE);
    spawner.spawn(cli_task(usb, store).unwrap());

    match credentials {
        Some(credentials) => {
            spawner.spawn(wifi_task(spawner, credentials, peripherals.WIFI).unwrap());
        }
        None => {
            hud::set_wifi_off();
            println!("wifi: idle until credentials are set");
        }
    }

    spawner.spawn(hud::serial_status_task().unwrap());
    idle().await
}

async fn idle() -> ! {
    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}
