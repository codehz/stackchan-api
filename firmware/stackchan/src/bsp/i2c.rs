//! Shared access to the internal I²C bus.
//!
//! The bus is blocking and not `Send`, but several async tasks (HUD battery
//! polling, RGB writes) need it. Access is serialized with an async mutex;
//! each critical section is short and contains no `.await`.

use core::cell::UnsafeCell;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Timer};

use super::{
    BoardI2c, ServoPowerError, assert_servo_power, battery_mv, battery_percent,
    deassert_servo_power, servo_power_latched, set_backlight as set_backlight_blocking,
    set_camera_rail as set_camera_rail_blocking,
};

struct Store(UnsafeCell<Option<BoardI2c>>);

// SAFETY: every access is made while `BUSY` is held.
unsafe impl Sync for Store {}

static STORE: Store = Store(UnsafeCell::new(None));
static BUSY: Mutex<CriticalSectionRawMutex, ()> = Mutex::new(());

pub async fn init(i2c: BoardI2c) {
    let _busy = BUSY.lock().await;
    // SAFETY: protected by `BUSY`.
    unsafe {
        *STORE.0.get() = Some(i2c);
    }
}

async fn with<R>(operation: impl FnOnce(&mut BoardI2c) -> R) -> Result<R, BusError> {
    let _busy = BUSY.lock().await;
    // SAFETY: protected by `BUSY`; the closure performs blocking work only.
    let slot = unsafe { &mut *STORE.0.get() };
    slot.as_mut().map(operation).ok_or(BusError::Unavailable)
}

#[derive(Debug)]
pub enum BusError {
    Unavailable,
    I2c(esp_hal::i2c::master::Error),
    ServoPower(ServoPowerError),
}

/// Re-asserts the PY32 VM EN (servo rail) if it is no longer latched.
///
/// Returns `true` when the rail had to be re-enabled, which means the servos
/// power-cycled and lost their mode, torque and goal state. The caller must
/// restore those before trusting any motion command.
pub async fn ensure_servo_power() -> Result<bool, BusError> {
    let latched = with(servo_power_latched)
        .await?
        .map_err(BusError::ServoPower)?;
    if latched {
        return Ok(false);
    }

    for attempt in 0..3 {
        match with(assert_servo_power)
            .await?
            .map_err(BusError::ServoPower)
        {
            Ok(()) => {
                // Same wake-up allowance as boot before the SCS0009 answers.
                Timer::after(Duration::from_millis(200)).await;
                let latched = with(servo_power_latched)
                    .await?
                    .map_err(BusError::ServoPower)?;
                if latched {
                    return Ok(true);
                }
            }
            Err(error) if attempt == 2 => return Err(error),
            Err(_) => {}
        }
        Timer::after(Duration::from_millis(20)).await;
    }

    Err(BusError::ServoPower(ServoPowerError::NotLatched))
}

pub async fn disable_servo_power() -> Result<(), BusError> {
    with(deassert_servo_power)
        .await?
        .map_err(BusError::ServoPower)
}

pub async fn set_camera_rail(on: bool) -> Result<(), BusError> {
    with(|i2c| set_camera_rail_blocking(i2c, on))
        .await?
        .map_err(BusError::I2c)
}

pub async fn set_backlight(on: bool) -> Result<(), BusError> {
    with(|i2c| set_backlight_blocking(i2c, on))
        .await?
        .map_err(BusError::I2c)
}

pub async fn with_i2c<R>(operation: impl FnOnce(&mut BoardI2c) -> R) -> Result<R, BusError> {
    with(operation).await
}

/// Battery state of charge and voltage, read back to back.
pub async fn battery() -> Result<(u8, u16), BusError> {
    with(|i2c| {
        let percent = battery_percent(i2c)?;
        let millivolts = battery_mv(i2c)?;
        Ok((percent, millivolts))
    })
    .await?
    .map_err(BusError::I2c)
}

/// Fills all 12 RGB LEDs with one colour. `r`, `g`, `b` are 0..=255.
///
/// PY32 pin 13 is the WS2812 data line. Factory firmware leaves it driving
/// green until the host sets direction/pull/drive, LED count, RAM, then the
/// refresh strobe — same sequence as M5Stack `hal_io_expander.cpp`.
pub async fn set_rgb(r: u8, g: u8, b: u8) -> Result<(), BusError> {
    const PY32_ADDRESS: u8 = 0x6F;
    const REG_GPIO_DIR_HI: u8 = 0x04;
    const REG_GPIO_PU_HI: u8 = 0x0A;
    const REG_GPIO_PD_HI: u8 = 0x0B;
    const REG_GPIO_DRV_HI: u8 = 0x14;
    const REG_LED_CFG: u8 = 0x24;
    const REG_LED_RAM: u8 = 0x30;
    const LED_PIN_BIT: u8 = 1 << (13 - 8);
    const LED_REFRESH_BIT: u8 = 1 << 6;
    const LEDS: u8 = 12;

    let pixel = ((r as u16 & 0xF8) << 8) | ((g as u16 & 0xFC) << 3) | (b as u16 >> 3);

    with(|i2c| -> Result<(), esp_hal::i2c::master::Error> {
        rmw_bit(i2c, PY32_ADDRESS, REG_GPIO_DIR_HI, LED_PIN_BIT, true)?;
        rmw_bit(i2c, PY32_ADDRESS, REG_GPIO_PD_HI, LED_PIN_BIT, false)?;
        rmw_bit(i2c, PY32_ADDRESS, REG_GPIO_PU_HI, LED_PIN_BIT, true)?;
        rmw_bit(i2c, PY32_ADDRESS, REG_GPIO_DRV_HI, LED_PIN_BIT, false)?;
        i2c.write(PY32_ADDRESS, &[REG_LED_CFG, LEDS])?;

        let lo = pixel as u8;
        let hi = (pixel >> 8) as u8;
        for index in 0..LEDS {
            i2c.write(PY32_ADDRESS, &[REG_LED_RAM + index * 2, lo, hi])?;
        }

        let mut cfg = [0u8; 1];
        i2c.write_read(PY32_ADDRESS, &[REG_LED_CFG], &mut cfg)?;
        i2c.write(PY32_ADDRESS, &[REG_LED_CFG, cfg[0] | LED_REFRESH_BIT])?;
        Ok(())
    })
    .await?
    .map_err(BusError::I2c)
}

fn rmw_bit(
    i2c: &mut BoardI2c,
    address: u8,
    register: u8,
    bit: u8,
    on: bool,
) -> Result<(), esp_hal::i2c::master::Error> {
    let mut value = [0u8; 1];
    i2c.write_read(address, &[register], &mut value)?;
    if on {
        value[0] |= bit;
    } else {
        value[0] &= !bit;
    }
    i2c.write(address, &[register, value[0]])
}
