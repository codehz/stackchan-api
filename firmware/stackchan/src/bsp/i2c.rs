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
    servo_power_latched,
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
        match with(assert_servo_power).await?.map_err(BusError::ServoPower) {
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
pub async fn set_rgb(r: u8, g: u8, b: u8) -> Result<(), BusError> {
    const PY32_ADDRESS: u8 = 0x6F;
    const REG_LED_CFG: u8 = 0x24;
    const REG_LED_RAM: u8 = 0x30;
    const LED_COUNT_MASK: u8 = 0x3F;
    const LED_REFRESH_BIT: u8 = 1 << 6;
    const LEDS: usize = 12;

    let pixel = ((r as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (b as u16 >> 3);

    with(|i2c| -> Result<(), esp_hal::i2c::master::Error> {
        // Preserve whatever configuration the PY32 already has, set the count.
        let mut config = [0u8; 1];
        i2c.write_read(PY32_ADDRESS, &[REG_LED_CFG], &mut config)?;
        let configured = (config[0] & !LED_COUNT_MASK) | LEDS as u8;
        i2c.write(PY32_ADDRESS, &[REG_LED_CFG, configured])?;

        let mut payload = [0u8; 1 + LEDS * 2];
        payload[0] = REG_LED_RAM;
        for index in 0..LEDS {
            payload[1 + index * 2] = (pixel & 0xFF) as u8;
            payload[2 + index * 2] = (pixel >> 8) as u8;
        }
        i2c.write(PY32_ADDRESS, &payload)?;

        // Latch: the PY32 clears the trigger bit itself.
        let mut current = [0u8; 1];
        i2c.write_read(PY32_ADDRESS, &[REG_LED_CFG], &mut current)?;
        i2c.write(PY32_ADDRESS, &[REG_LED_CFG, current[0] | LED_REFRESH_BIT])?;
        Ok(())
    })
    .await?
    .map_err(BusError::I2c)
}
