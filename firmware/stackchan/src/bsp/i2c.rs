//! Shared access to the internal I²C bus.
//!
//! The bus is blocking and not `Send`, but several async tasks (HUD battery
//! polling, RGB writes) need it. Access is serialized with an async mutex;
//! each critical section is short and contains no `.await`.

use embassy_time::{Duration, Timer};

use super::{
    BoardI2c, ServoPowerError, assert_servo_power, battery_mv, battery_percent,
    deassert_servo_power, rmw_bit, servo_power_latched, set_backlight as set_backlight_blocking,
    set_camera_power as set_camera_power_blocking,
};
use crate::exclusive::Exclusive;

static STORE: Exclusive<BoardI2c> = Exclusive::new();

pub async fn init(i2c: BoardI2c) {
    STORE.set(i2c).await;
}

async fn with<R>(operation: impl FnOnce(&mut BoardI2c) -> R) -> Result<R, BusError> {
    STORE.with(operation).await.ok_or(BusError::Unavailable)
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

pub async fn set_backlight(on: bool) -> Result<(), BusError> {
    with(|i2c| set_backlight_blocking(i2c, on))
        .await?
        .map_err(BusError::I2c)
}

/// Restores the three camera rails. Hop `media` and deep-idle wake must do this
/// themselves: an unpowered GC0308 leaves SCCB dead until the AXP rails are
/// rewritten.
pub async fn reassert_power_rails() -> Result<(), BusError> {
    with(|i2c| set_camera_power_blocking(i2c, true))
        .await?
        .map_err(BusError::I2c)
}

/// Cuts or restores all camera-module rails (ALDO3 + BLDO1 + BLDO2).
pub async fn set_camera_power(on: bool) -> Result<(), BusError> {
    with(|i2c| set_camera_power_blocking(i2c, on))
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

/// IEC 61966-2-1 sRGB EOTF: encoded 8-bit → linear 8-bit.
///
/// API / hop RGB is sRGB (HTML color picker). WS2812 PWM is linear light;
/// PY32 LED RAM is RGB565 of that linear value.
const SRGB_TO_LINEAR: [u8; 256] = [
    0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3,
    4, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 8, 8, 8, 8, 9, 9, 9, 10, 10, 10, 11, 11, 12,
    12, 12, 13, 13, 13, 14, 14, 15, 15, 16, 16, 17, 17, 17, 18, 18, 19, 19, 20, 20, 21, 22, 22, 23,
    23, 24, 24, 25, 25, 26, 27, 27, 28, 29, 29, 30, 30, 31, 32, 32, 33, 34, 35, 35, 36, 37, 37, 38,
    39, 40, 41, 41, 42, 43, 44, 45, 45, 46, 47, 48, 49, 50, 51, 51, 52, 53, 54, 55, 56, 57, 58, 59,
    60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 76, 77, 78, 79, 80, 81, 82, 84, 85,
    86, 87, 88, 90, 91, 92, 93, 95, 96, 97, 99, 100, 101, 103, 104, 105, 107, 108, 109, 111, 112,
    114, 115, 116, 118, 119, 121, 122, 124, 125, 127, 128, 130, 131, 133, 134, 136, 138, 139, 141,
    142, 144, 146, 147, 149, 151, 152, 154, 156, 157, 159, 161, 163, 164, 166, 168, 170, 171, 173,
    175, 177, 179, 181, 183, 184, 186, 188, 190, 192, 194, 196, 198, 200, 202, 204, 206, 208, 210,
    212, 214, 216, 218, 220, 222, 224, 226, 229, 231, 233, 235, 237, 239, 242, 244, 246, 248, 250,
    253, 255,
];

fn srgb_channel_bits(encoded: u8, bits: u32) -> u16 {
    let linear = u16::from(SRGB_TO_LINEAR[encoded as usize]);
    let max = (1u16 << bits) - 1;
    (linear * max + 127) / 255
}

fn srgb_to_rgb565(r: u8, g: u8, b: u8) -> u16 {
    (srgb_channel_bits(r, 5) << 11) | (srgb_channel_bits(g, 6) << 5) | srgb_channel_bits(b, 5)
}

/// Fills all 12 RGB LEDs with one colour. `r`, `g`, `b` are sRGB 0..=255.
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

    let pixel = srgb_to_rgb565(r, g, b);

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
