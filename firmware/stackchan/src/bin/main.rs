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
use esp_hal::clock::CpuClock;
use esp_hal::delay::Delay;
use esp_hal::ram;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::usb::usb_serial_jtag::UsbSerialJtag;
use esp_println::println;
use stackchan::bsp;
use stackchan::hud;
use stackchan::net::wifi_task;
use stackchan::provision::{Credentials, Store, cli_task};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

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
    match bsp::init_display(
        peripherals.SPI2,
        peripherals.GPIO36,
        peripherals.GPIO37,
        peripherals.GPIO3,
        peripherals.GPIO35,
    ) {
        Ok(display) => {
            println!("lcd: ILI9342C ready");
            spawner.spawn(hud::hud_task(display, i2c).unwrap());
        }
        Err(error) => println!("lcd: {error}"),
    }

    let mut store = match Store::open(peripherals.FLASH) {
        Ok(store) => Some(store),
        Err(error) => {
            println!("nvs: unavailable ({error:?})");
            None
        }
    };

    println!();
    println!(
        "stackchan {} starting on ESP32-S3",
        env!("CARGO_PKG_VERSION")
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
            spawner
                .spawn(wifi_task(spawner, credentials, peripherals.WIFI).unwrap());
        }
        None => {
            hud::set_wifi_off();
            println!("wifi: idle until credentials are set");
        }
    }

    let mut tick: u32 = 0;
    loop {
        println!("tick {tick}");
        tick = tick.wrapping_add(1);
        Timer::after(Duration::from_secs(1)).await;
    }
}
