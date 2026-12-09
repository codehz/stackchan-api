//! CoreS3 board support: PMIC rails, the AW9523 reset expander and the LCD.
//!
//! Pin map and register values follow M5Stack's CoreS3 reference init; the
//! panel is an ILI9342C on SPI2 with its reset line behind the AW9523.

use core::sync::atomic::{AtomicU8, Ordering};

use embedded_hal::delay::DelayNs;
use esp_hal::Blocking;
use esp_hal::delay::Delay;
use esp_hal::i2c::master::{Config as I2cConfig, I2c};

pub mod display;
pub mod i2c;
pub mod pins;

pub use pins::{AudioPins, Board, CameraPins, DisplayPins, I2cPins, ServoUartPins};

/// Internal I2C bus: SDA = GPIO12, SCL = GPIO11.
pub type BoardI2c = I2c<'static, Blocking>;

pub const AXP2101_ADDRESS: u8 = 0x34;
pub const AW9523_ADDRESS: u8 = 0x58;

const AXP_REG_BAT_GAUGE: u8 = 0xA4;
const AXP_REG_BAT_ADC_HI: u8 = 0x34;
const AXP_REG_LDO_ONOFF: u8 = 0x90;
const AXP_ALDO3: u8 = 1 << 2;
const AXP_BLDO1: u8 = 1 << 4;
const AXP_BLDO2: u8 = 1 << 5;
const AXP_DLDO1: u8 = 1 << 7;
/// Camera rails cut in deep idle: ALDO3 `VDDCAM_3V3` (I/O + oscillator),
/// BLDO1 `AVDD` (analogue) and BLDO2 `DVDD` (digital core + SCCB I/O).
///
/// Verified on hardware: leaving deep idle restores all three before any other
/// I²C access, and the GC0308 re-initialises normally. Keep that ordering —
/// `leave_deep_idle` must write this register first.
const AXP_CAMERA_RAILS: u8 = AXP_ALDO3 | AXP_BLDO1 | AXP_BLDO2;
const AW_P1_BACKLIGHT_BOOST: u8 = 1 << 7;

static LDO_ONOFF: AtomicU8 = AtomicU8::new(0xBF);

/// CoreS3 AXP2101 defaults: audio/camera/screen rails, power-key timing and
/// the ADC block. Register values from the M5Stack reference init.
const AXP_INIT: &[(u8, u8)] = &[
    (0x92, 13),   // ALDO1 = 1.8 V, AW88298
    (0x93, 28),   // ALDO2 = 3.3 V, ES7210
    (0x94, 28),   // ALDO3 = 3.3 V, camera VDDCAM_3V3
    (0x95, 28),   // ALDO4 = 3.3 V, TF card
    (0x96, 28),   // BLDO1 = 3.3 V, camera AVDD
    (0x97, 28),   // BLDO2 = 3.3 V, camera DVDD
    (0x90, 0xBF), // enable ALDO1..4 + BLDO1..2
    (0x27, 0x00), // power-key hold timing
    (0x10, 0x30), // PMU common config, internal off-discharge
    (0x12, 0x00), // BATFET disable
    (0x68, 0x01), // battery detection
    (0x69, 0x13), // charger LED behavior
    (0x99, 28),   // DLDO1 = 3.3 V, backlight level
    (0x30, 0x0F), // ADC enable
];

const AW_OUTPUT_P0: u8 = 0x02;
const AW_OUTPUT_P1: u8 = 0x03;
const AW_DIR_P0: u8 = 0x04;
const AW_DIR_P1: u8 = 0x05;
const AW_CONTROL: u8 = 0x11;
const AW_LEDMODE_P0: u8 = 0x12;
const AW_LEDMODE_P1: u8 = 0x13;

const AW_P0_OUTPUT: u8 = 0b0000_0111;
const AW_P0_AW88298_EN: u8 = 1 << 2;

const AW_P1_OUTPUT: u8 = 0b1000_1111;
const AW_P1_LCD_RESET: u8 = 0b1000_0001;
const AW_P0_DIR: u8 = 0b0001_1000;
const AW_P1_DIR: u8 = 0b0000_1100;

pub fn new_i2c(pins: I2cPins) -> BoardI2c {
    let config = I2cConfig::default().with_frequency(esp_hal::time::Rate::from_khz(100));
    I2c::new(pins.i2c0, config)
        .expect("I2C0 configuration is valid")
        .with_sda(pins.sda)
        .with_scl(pins.scl)
}

/// Applies the AXP2101 CoreS3 defaults and pulses the LCD reset through the
/// AW9523. Must run before display init: the panel latches a bad state when
/// its rails come up after the reset.
pub fn init_power(
    i2c: &mut BoardI2c,
    delay: &mut Delay,
) -> Result<(), esp_hal::i2c::master::Error> {
    for &(register, value) in AXP_INIT {
        i2c.write(AXP2101_ADDRESS, &[register, value])?;
    }

    // AW9523 defaults: outputs first, then direction, then GPIO mode.
    for &(register, value) in &[
        (AW_OUTPUT_P0, AW_P0_OUTPUT),
        (AW_OUTPUT_P1, AW_P1_OUTPUT),
        (AW_DIR_P0, AW_P0_DIR),
        (AW_DIR_P1, AW_P1_DIR),
        (AW_CONTROL, 0x10),
        (AW_LEDMODE_P0, 0xFF),
        (AW_LEDMODE_P1, 0xFF),
    ] {
        i2c.write(AW9523_ADDRESS, &[register, value])?;
    }

    // LCD_RST = P1_1; keep the backlight-boost enable (P1_7) high.
    i2c.write(AW9523_ADDRESS, &[AW_OUTPUT_P1, AW_P1_LCD_RESET])?;
    delay.delay_ms(20);
    i2c.write(AW9523_ADDRESS, &[AW_OUTPUT_P1, AW_P1_OUTPUT])?;
    delay.delay_ms(120);
    Ok(())
}

const PY32_ADDRESS: u8 = 0x6F;
const PY32_REG_DIR_LO: u8 = 0x03;
const PY32_REG_OUT_LO: u8 = 0x05;
const PY32_REG_PULLUP_LO: u8 = 0x09;
const PY32_SERVO_POWER_BIT: u8 = 1;

/// Failure to bring up the PY32 VM EN line that powers the servos.
#[derive(Debug)]
pub enum ServoPowerError {
    I2c(esp_hal::i2c::master::Error),
    /// The output register was written but bit 0 never read back high.
    NotLatched,
}

impl From<esp_hal::i2c::master::Error> for ServoPowerError {
    fn from(error: esp_hal::i2c::master::Error) -> Self {
        Self::I2c(error)
    }
}

/// Drives PY32 pin 0 (VM EN) high. Does not wait for the rail to settle.
pub fn assert_servo_power(i2c: &mut BoardI2c) -> Result<(), ServoPowerError> {
    for register in [PY32_REG_DIR_LO, PY32_REG_PULLUP_LO, PY32_REG_OUT_LO] {
        let mut value = [0u8];
        i2c.write_read(PY32_ADDRESS, &[register], &mut value)?;
        value[0] |= PY32_SERVO_POWER_BIT;
        i2c.write(PY32_ADDRESS, &[register, value[0]])?;
    }
    Ok(())
}

/// Reads back the VM EN output latch so a write that never latched is visible.
pub fn servo_power_latched(i2c: &mut BoardI2c) -> Result<bool, ServoPowerError> {
    let mut value = [0u8];
    i2c.write_read(PY32_ADDRESS, &[PY32_REG_OUT_LO], &mut value)?;
    Ok(value[0] & PY32_SERVO_POWER_BIT != 0)
}

/// Raises the servo power rail and confirms the PY32 actually latched it.
///
/// A write can be acknowledged while the output level never changes (the
/// PY32 may also have reset at runtime); without the readback every later
/// move would be silently ignored.
pub fn enable_servo_power(i2c: &mut BoardI2c, delay: &mut Delay) -> Result<(), ServoPowerError> {
    for attempt in 0..3 {
        assert_servo_power(i2c)?;
        // Let the servo rail settle before any SCS traffic.
        delay.delay_ms(200);
        if servo_power_latched(i2c)? {
            return Ok(());
        }
        if attempt == 2 {
            return Err(ServoPowerError::NotLatched);
        }
        delay.delay_ms(20);
    }
    Err(ServoPowerError::NotLatched)
}

/// Drops PY32 VM EN. Pose is held mechanically; mode/torque are lost.
pub fn deassert_servo_power(i2c: &mut BoardI2c) -> Result<(), ServoPowerError> {
    let mut value = [0u8];
    i2c.write_read(PY32_ADDRESS, &[PY32_REG_OUT_LO], &mut value)?;
    value[0] &= !PY32_SERVO_POWER_BIT;
    i2c.write(PY32_ADDRESS, &[PY32_REG_OUT_LO, value[0]])?;
    Ok(())
}

/// LCD backlight: DLDO1 → `VCC_BL` and the AW9523 boost. Camera rails are
/// controlled by [`set_camera_power`], not by the screen.
pub fn set_backlight(i2c: &mut BoardI2c, on: bool) -> Result<(), esp_hal::i2c::master::Error> {
    set_ldo_bits(i2c, AXP_DLDO1, on)?;
    rmw_bit(i2c, AW9523_ADDRESS, AW_OUTPUT_P1, AW_P1_BACKLIGHT_BOOST, on)
}

fn set_ldo_bits(i2c: &mut BoardI2c, bits: u8, on: bool) -> Result<(), esp_hal::i2c::master::Error> {
    let mut value = LDO_ONOFF.load(Ordering::Relaxed);
    if on {
        value |= bits;
    } else {
        value &= !bits;
    }
    i2c.write(AXP2101_ADDRESS, &[AXP_REG_LDO_ONOFF, value])?;
    LDO_ONOFF.store(value, Ordering::Relaxed);
    Ok(())
}

/// ALDO3 only (`VDDCAM_3V3`). Off/on resets a sensor whose SCCB slave has
/// stopped ACKing after a long DMA park. Callers must not hold this across a
/// delay: pulse the rail with the I²C lock dropped between edges.
pub fn set_camera_rail(i2c: &mut BoardI2c, on: bool) -> Result<(), esp_hal::i2c::master::Error> {
    set_ldo_bits(i2c, AXP_ALDO3, on)
}

/// Deep-idle camera rails: ALDO3 (`VDDCAM_3V3`), BLDO1 (`AVDD`) and
/// BLDO2 (`DVDD`).
///
/// GC0308 has no usable software standby here (PWDN is tied low), so deep
/// idle removes all of its rails. See [`AXP_CAMERA_RAILS`] for the wake order.
pub fn set_camera_power(i2c: &mut BoardI2c, on: bool) -> Result<(), esp_hal::i2c::master::Error> {
    set_ldo_bits(i2c, AXP_CAMERA_RAILS, on)
}

pub(crate) fn rmw_bit(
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

/// AW9523 P0_2, M5Unified speaker path (`_core_s3_aw9523_bit(0x02, 0x04)`).
pub(crate) fn set_aw88298_enable(
    i2c: &mut BoardI2c,
    on: bool,
) -> Result<(), esp_hal::i2c::master::Error> {
    rmw_bit(i2c, AW9523_ADDRESS, AW_OUTPUT_P0, AW_P0_AW88298_EN, on)
}
/// Battery voltage in millivolts from the AXP2101 ADC (14-bit, mV).
pub fn battery_mv(i2c: &mut BoardI2c) -> Result<u16, esp_hal::i2c::master::Error> {
    let mut adc = [0u8; 2];
    i2c.write_read(AXP2101_ADDRESS, &[AXP_REG_BAT_ADC_HI], &mut adc)?;
    Ok((((adc[0] & 0x3F) as u16) << 8) | adc[1] as u16)
}

/// Battery state-of-charge from the AXP2101 fuel gauge, in percent.
pub fn battery_percent(i2c: &mut BoardI2c) -> Result<u8, esp_hal::i2c::master::Error> {
    let mut value = [0u8];
    i2c.write_read(AXP2101_ADDRESS, &[AXP_REG_BAT_GAUGE], &mut value)?;
    Ok(value[0].min(100))
}

pub use display::{LcdDisplay, init_display};
