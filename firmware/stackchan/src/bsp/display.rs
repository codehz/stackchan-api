//! ILI9342C panel on SPI2.
//!
//! SCK = GPIO36, MOSI = GPIO37, CS = GPIO3, DC = GPIO35. Reset is driven by
//! the AW9523 (see [`super::init_power`]), so mipidsi uses `NoResetPin`.

use embedded_hal_bus::spi::ExclusiveDevice;
use esp_hal::Blocking;
use esp_hal::delay::Delay;
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::peripherals::{GPIO3, GPIO35, GPIO36, GPIO37, SPI2};
use esp_hal::spi::Mode as SpiMode;
use esp_hal::spi::master::{Config as SpiConfig, Spi};
use esp_hal::time::Rate;
use mipidsi::interface::SpiInterface;
use mipidsi::models::ILI9342CRgb565;
use mipidsi::options::{ColorInversion, ColorOrder};
use mipidsi::{Builder, Display, NoResetPin};
use static_cell::StaticCell;

type LcdSpi = ExclusiveDevice<Spi<'static, Blocking>, Output<'static>, Delay>;
type LcdDi = SpiInterface<'static, LcdSpi, Output<'static>>;

pub type LcdDisplay = Display<LcdDi, ILI9342CRgb565, NoResetPin>;

pub fn init_display(
    spi: SPI2<'static>,
    sck: GPIO36<'static>,
    mosi: GPIO37<'static>,
    cs: GPIO3<'static>,
    dc: GPIO35<'static>,
) -> Result<LcdDisplay, &'static str> {
    let config = SpiConfig::default()
        .with_frequency(Rate::from_mhz(40))
        .with_mode(SpiMode::_0);
    let spi = Spi::new(spi, config)
        .map_err(|_| "SPI2 config rejected")?
        .with_sck(sck)
        .with_mosi(mosi);

    let cs = Output::new(cs, Level::High, OutputConfig::default());
    let dc = Output::new(dc, Level::Low, OutputConfig::default());

    let device = ExclusiveDevice::new(spi, cs, Delay::new()).map_err(|_| "CS pin error")?;

    static SPI_DI_BUF: StaticCell<[u8; 4096]> = StaticCell::new();
    let di = SpiInterface::new(device, dc, SPI_DI_BUF.init([0; 4096]));

    Builder::new(ILI9342CRgb565, di)
        .display_size(320, 240)
        .color_order(ColorOrder::Bgr)
        .invert_colors(ColorInversion::Inverted)
        .init(&mut Delay::new())
        .map_err(|_| "ILI9342C init failed")
}
