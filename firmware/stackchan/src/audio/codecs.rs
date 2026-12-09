//! ES7210 mic ADC and AW88298 speaker amp register setup.

use embedded_hal::delay::DelayNs;
use esp_hal::delay::Delay;

use crate::bsp::BoardI2c;

#[derive(Debug)]
pub enum CodecError {
    I2c(esp_hal::i2c::master::Error),
    BadChipId(u16),
}

impl From<esp_hal::i2c::master::Error> for CodecError {
    fn from(error: esp_hal::i2c::master::Error) -> Self {
        Self::I2c(error)
    }
}

const ES7210_ADDRESS: u8 = 0x40;
const AW88298_ADDRESS: u8 = 0x36;

pub fn init_es7210(i2c: &mut BoardI2c, delay: &mut Delay) -> Result<(), CodecError> {
    // M5Unified CoreS3 `_microphone_enabled_cb_cores3`. `0x11=0x60` is 16-bit
    // Philips I2S; leaving the reset default (24-bit) against Data16Channel16
    // captures as constant clipping/hash that drowns the mics.
    write_reg8(i2c, ES7210_ADDRESS, 0x00, 0xFF)?;
    delay.delay_ms(5);
    for (register, value) in [
        (0x00, 0x41), // RESET_CTL, CSM on
        (0x01, 0x1F), // clocks off while analog is programmed
        (0x06, 0x00), // digital power up
        (0x07, 0x20), // OSR
        (0x08, 0x10), // slave, 2ch
        (0x09, 0x30),
        (0x0A, 0x30),
        (0x20, 0x0A), // ADC34 HPF
        (0x21, 0x2A),
        (0x22, 0x0A), // ADC12 HPF
        (0x23, 0x2A),
        (0x02, 0xC1), // 4.096 MHz MCLK: adc_div=1, doubler, dll bypass
        (0x04, 0x01),
        (0x05, 0x00),
        (0x11, 0x60), // SP_WL=16-bit, I2S
        (0x40, 0x42), // analog on, VX2 off (VDDA=3.3 V)
        (0x41, 0x70), // MICBIAS12 ~2.87 V
        (0x42, 0x70),
        (0x43, 0x1B), // MIC1 select, 33 dB
        (0x44, 0x1B), // MIC2 select, 33 dB
        (0x45, 0x00),
        (0x46, 0x00),
        (0x47, 0x00), // PGA full power (0x08 is LP_PGA)
        (0x48, 0x00),
        (0x49, 0x00),
        (0x4A, 0x00),
        (0x4B, 0x00), // MIC12 analog on
        (0x4C, 0xFF), // MIC34 analog off
        (0x01, 0x14), // ADC12 clocks on, ADC34 analog/MCLK off
    ] {
        write_reg8(i2c, ES7210_ADDRESS, register, value)?;
    }
    Ok(())
}

pub fn init_aw88298(i2c: &mut BoardI2c, delay: &mut Delay) -> Result<(), CodecError> {
    crate::bsp::set_aw88298_enable(i2c, true)?;

    delay.delay_ms(5);
    let mut id = [0u8; 2];
    i2c.write_read(AW88298_ADDRESS, &[0x00], &mut id)?;
    let chip_id = u16::from_be_bytes(id);
    if chip_id != 0x1852 {
        return Err(CodecError::BadChipId(chip_id));
    }

    write_reg16(i2c, AW88298_ADDRESS, 0x00, 0x55AA)?;
    delay.delay_ms(5);
    // M5Unified CoreS3 `_speaker_enabled_cb_cores3`: I2SBCK=16*2, I2SSR=16 kHz.
    // HAGCCFG4 0x0C: VOL is the high byte (−6 dB steps in [7:4]); 0x0064 is
    // 0 dB + HOLDTH=0x64, not "volume 100". 0 dB + boost-off clips the 1 W speaker.
    write_reg16(i2c, AW88298_ADDRESS, 0x61, 0x0673)?; // boost off
    write_reg16(i2c, AW88298_ADDRESS, 0x04, 0x4040)?; // I2SEN=1 AMPPD=0 PWDN=0
    write_reg16(i2c, AW88298_ADDRESS, 0x05, 0x0008)?; // unmuted
    write_reg16(i2c, AW88298_ADDRESS, 0x06, 0x34C3)?; // 0x14C3 | INPLEV (−6 dB)
    write_reg16(i2c, AW88298_ADDRESS, 0x0C, 0x1064)?; // VOL −6 dB, HOLDTH default
    Ok(())
}

/// Park both codecs. Call only after I2S DMA has stopped.
///
/// AW88298: PWDN=1 (all circuits down, I²C still ACKs); PWDN against a live
/// TX underruns the shared bus, hence the DMA-park ordering. ES7210: chip
/// reset, same as M5Unified mic-disable.
pub fn sleep_codecs(i2c: &mut BoardI2c) -> Result<(), CodecError> {
    write_reg16(i2c, AW88298_ADDRESS, 0x04, 0x4003)?; // PWDN=1 AMPPD=1 I2SEN=0
    crate::bsp::set_aw88298_enable(i2c, false)?;
    write_reg8(i2c, ES7210_ADDRESS, 0x00, 0xFF)?; // RESET_CTL
    Ok(())
}

fn write_reg8(i2c: &mut BoardI2c, address: u8, register: u8, value: u8) -> Result<(), CodecError> {
    i2c.write(address, &[register, value])?;
    Ok(())
}

fn write_reg16(
    i2c: &mut BoardI2c,
    address: u8,
    register: u8,
    value: u16,
) -> Result<(), CodecError> {
    let bytes = value.to_be_bytes();
    i2c.write(address, &[register, bytes[0], bytes[1]])?;
    Ok(())
}
