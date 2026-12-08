//! Blocking SCCB bring-up for the GC0308 on the internal I²C bus.
//!
//! Register table copied from `espressif/esp32-camera`
//! (`sensors/private_include/gc0308_settings.h`, Apache-2.0) via the
//! MIT/Apache-licensed `gc0308` driver of stackchan-kai; see
//! [`super::gc0308_regs`].

use embedded_hal::delay::DelayNs;
use esp_hal::delay::Delay;

use crate::bsp::BoardI2c;

pub use super::gc0308_regs::DEFAULT_REGS;

pub const ADDRESS: u8 = 0x21;
pub const CHIP_ID: u8 = 0x9B;

const REG_CHIP_ID: u8 = 0x00;
const REG_PAGE_SELECT: u8 = 0xFE;
const REG_RESET: u8 = 0xFE;
const REG_OUTPUT_FMT: u8 = 0x24;
const REG_IO_OUTPUT: u8 = 0xF2;
const REG_PCLK_DIV: u8 = 0x28;

const REG_ROW_START_H: u8 = 0x05;
const REG_ROW_START_L: u8 = 0x06;
const REG_COL_START_H: u8 = 0x07;
const REG_COL_START_L: u8 = 0x08;
const REG_WIN_HEIGHT_H: u8 = 0x09;
const REG_WIN_HEIGHT_L: u8 = 0x0A;
const REG_WIN_WIDTH_H: u8 = 0x0B;
const REG_WIN_WIDTH_L: u8 = 0x0C;

const REG_SUBSAMPLE_EN: u8 = 0x53;
const REG_SUBSAMPLE_MODE: u8 = 0x54;
const REG_SUBSAMPLE_EN2: u8 = 0x55;
const REG_SUBSAMPLE_Y0: u8 = 0x56;
const REG_SUBSAMPLE_Y1: u8 = 0x57;
const REG_SUBSAMPLE_UV0: u8 = 0x58;
const REG_SUBSAMPLE_UV1: u8 = 0x59;

const SOFT_RESET_PAYLOAD: u8 = 0xF0;
pub(crate) const POWER_ON_DELAY_MS: u32 = 60;
pub(crate) const SOFT_RESET_DELAY_MS: u32 = 80;
pub(crate) const DEFAULTS_SETTLE_MS: u32 = 80;

const QVGA_SUBSAMPLE_MODE: u8 = 0x22;
const VGA_SUBSAMPLE_MODE: u8 = 0x11;
const QVGA_WINDOW_WIDTH: u16 = 640 + 8;
const QVGA_WINDOW_HEIGHT: u16 = 480 + 8;
const STREAM_ON_IO_OUTPUT: u8 = 0x02;

#[derive(Debug)]
pub enum Gc0308Error {
    I2c(esp_hal::i2c::master::Error),
    BadChipId(u8),
}

impl From<esp_hal::i2c::master::Error> for Gc0308Error {
    fn from(error: esp_hal::i2c::master::Error) -> Self {
        Self::I2c(error)
    }
}

pub fn probe_id(i2c: &mut BoardI2c) -> Result<u8, Gc0308Error> {
    let mut id = [0u8];
    i2c.write_read(ADDRESS, &[REG_CHIP_ID], &mut id)?;
    Ok(id[0])
}

pub fn soft_reset(i2c: &mut BoardI2c) -> Result<(), Gc0308Error> {
    write(i2c, REG_RESET, SOFT_RESET_PAYLOAD)
}

pub fn apply_defaults(i2c: &mut BoardI2c) -> Result<(), Gc0308Error> {
    for &(register, value) in DEFAULT_REGS {
        write(i2c, register, value)?;
    }
    Ok(())
}

pub fn configure_stream(i2c: &mut BoardI2c, vga: bool) -> Result<(), Gc0308Error> {
    select_page(i2c, 0)?;
    update_bits(i2c, REG_OUTPUT_FMT, 0x0F, 0b0010)?;
    set_size(i2c, vga)?;
    // Keep PCLK at half rate for both modes: 1:1 VGA streaming outruns the
    // CPU's internal-SRAM → PSRAM copy at full PCLK, and rewriting the divider
    // while the sensor streams wedges its SCCB slave (next init NACKs).
    select_page(i2c, 0)?;
    update_bits(i2c, REG_PCLK_DIV, 0x70, 0x10)
}

/// Resets the sensor, applies the default table and configures YUV422
/// streaming at the requested subsample ratio.
pub fn init(i2c: &mut BoardI2c, delay: &mut Delay, vga: bool) -> Result<(), Gc0308Error> {
    delay.delay_ms(POWER_ON_DELAY_MS);
    let id = probe_id(i2c)?;
    if id != CHIP_ID {
        return Err(Gc0308Error::BadChipId(id));
    }
    soft_reset(i2c)?;
    delay.delay_ms(SOFT_RESET_DELAY_MS);
    apply_defaults(i2c)?;
    delay.delay_ms(DEFAULTS_SETTLE_MS);
    configure_stream(i2c, vga)
}

/// Switch resolution without a sensor reset: window and subsample ratio only.
/// Used to swap QVGA live ↔ VGA still while the sensor keeps streaming (the
/// full [`init`] costs ~300 ms in reset-settle delays). PCLK stays put: see
/// [`init`].
pub fn set_size(i2c: &mut BoardI2c, vga: bool) -> Result<(), Gc0308Error> {
    set_output_size(i2c, vga)
}

/// Same 648×488 window: VGA is 1:1 subsample, QVGA is 1/2 on both axes.
pub fn set_output_size(i2c: &mut BoardI2c, vga: bool) -> Result<(), Gc0308Error> {
    select_page(i2c, 0)?;
    for (register, value) in [
        (REG_ROW_START_H, 0x00),
        (REG_ROW_START_L, 0x00),
        (REG_COL_START_H, 0x00),
        (REG_COL_START_L, 0x00),
        (REG_WIN_HEIGHT_H, (QVGA_WINDOW_HEIGHT >> 8) as u8),
        (REG_WIN_HEIGHT_L, QVGA_WINDOW_HEIGHT as u8),
        (REG_WIN_WIDTH_H, (QVGA_WINDOW_WIDTH >> 8) as u8),
        (REG_WIN_WIDTH_L, QVGA_WINDOW_WIDTH as u8),
    ] {
        write(i2c, register, value)?;
    }

    select_page(i2c, 1)?;
    // esp32-camera: 1:1 is mode 0x11 with subsample enable bits still on.
    // Clearing 0x53/0x55 stops vsync on this module.
    write(i2c, REG_SUBSAMPLE_EN, 0x80)?;
    write(i2c, REG_SUBSAMPLE_EN2, 0x01)?;
    write(
        i2c,
        REG_SUBSAMPLE_MODE,
        if vga {
            VGA_SUBSAMPLE_MODE
        } else {
            QVGA_SUBSAMPLE_MODE
        },
    )?;
    for (register, value) in [
        (REG_SUBSAMPLE_Y0, 0x00),
        (REG_SUBSAMPLE_Y1, 0x00),
        (REG_SUBSAMPLE_UV0, 0x00),
        (REG_SUBSAMPLE_UV1, 0x00),
    ] {
        write(i2c, register, value)?;
    }

    select_page(i2c, 0)?;
    write(i2c, REG_IO_OUTPUT, STREAM_ON_IO_OUTPUT)?;
    Ok(())
}

fn select_page(i2c: &mut BoardI2c, page: u8) -> Result<(), Gc0308Error> {
    write(i2c, REG_PAGE_SELECT, page)
}

fn update_bits(i2c: &mut BoardI2c, register: u8, mask: u8, value: u8) -> Result<(), Gc0308Error> {
    let mut current = [0u8];
    i2c.write_read(ADDRESS, &[register], &mut current)?;
    write(i2c, register, (current[0] & !mask) | (value & mask))
}

fn write(i2c: &mut BoardI2c, register: u8, value: u8) -> Result<(), Gc0308Error> {
    i2c.write(ADDRESS, &[register, value])?;
    Ok(())
}
