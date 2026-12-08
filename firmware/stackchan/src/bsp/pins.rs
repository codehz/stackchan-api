//! CoreS3 + StackChan pin groups. GPIO numbers live here, not in `main`.

use esp_hal::peripherals::{
    CPU_CTRL, DMA_CH0, DMA_CH1, FLASH, FROM_CPU_INTR0, FROM_CPU_INTR1, GPIO0, GPIO3, GPIO6, GPIO7,
    GPIO11, GPIO12, GPIO13, GPIO14, GPIO15, GPIO16, GPIO33, GPIO34, GPIO35, GPIO36, GPIO37, GPIO38,
    GPIO39, GPIO40, GPIO41, GPIO42, GPIO45, GPIO46, GPIO47, GPIO48, I2C0, I2S0, LCD_CAM, PSRAM,
    SPI2, TIMG0, UART1, USB_DEVICE, WIFI,
};

/// CoreS3 peripherals grouped by subsystem. GPIO numbers live here, not in `main`.
pub struct Board {
    pub psram: PSRAM<'static>,
    pub timg0: TIMG0<'static>,
    pub from_cpu_intr0: FROM_CPU_INTR0<'static>,
    pub i2c: I2cPins,
    pub audio: AudioPins,
    pub display: DisplayPins,
    pub camera: CameraPins,
    pub servo: ServoUartPins,
    pub wifi: WIFI<'static>,
    pub usb: USB_DEVICE<'static>,
    pub flash: FLASH<'static>,
    pub cpu_ctrl: CPU_CTRL<'static>,
    pub from_cpu_intr1: FROM_CPU_INTR1<'static>,
}

pub struct I2cPins {
    pub i2c0: I2C0<'static>,
    pub sda: GPIO12<'static>,
    pub scl: GPIO11<'static>,
}

pub struct AudioPins {
    pub i2s: I2S0<'static>,
    pub dma: DMA_CH0<'static>,
    pub mclk: GPIO0<'static>,
    pub bclk: GPIO34<'static>,
    pub ws: GPIO33<'static>,
    pub din: GPIO14<'static>,
    pub dout: GPIO13<'static>,
}

pub struct DisplayPins {
    pub spi: SPI2<'static>,
    pub sck: GPIO36<'static>,
    pub mosi: GPIO37<'static>,
    pub cs: GPIO3<'static>,
    pub dc: GPIO35<'static>,
}

pub struct CameraPins {
    pub lcd_cam: LCD_CAM<'static>,
    pub dma: DMA_CH1<'static>,
    pub pclk: GPIO45<'static>,
    pub href: GPIO38<'static>,
    pub vsync: GPIO46<'static>,
    pub d0: GPIO39<'static>,
    pub d1: GPIO40<'static>,
    pub d2: GPIO41<'static>,
    pub d3: GPIO42<'static>,
    pub d4: GPIO15<'static>,
    pub d5: GPIO16<'static>,
    pub d6: GPIO48<'static>,
    pub d7: GPIO47<'static>,
}

pub struct ServoUartPins {
    pub uart: UART1<'static>,
    pub tx: GPIO6<'static>,
    pub rx: GPIO7<'static>,
}

impl Board {
    pub fn from_peripherals(p: esp_hal::peripherals::Peripherals) -> Self {
        Self {
            psram: p.PSRAM,
            timg0: p.TIMG0,
            from_cpu_intr0: p.FROM_CPU_INTR0,
            i2c: I2cPins {
                i2c0: p.I2C0,
                sda: p.GPIO12,
                scl: p.GPIO11,
            },
            audio: AudioPins {
                i2s: p.I2S0,
                dma: p.DMA_CH0,
                mclk: p.GPIO0,
                bclk: p.GPIO34,
                ws: p.GPIO33,
                din: p.GPIO14,
                dout: p.GPIO13,
            },
            display: DisplayPins {
                spi: p.SPI2,
                sck: p.GPIO36,
                mosi: p.GPIO37,
                cs: p.GPIO3,
                dc: p.GPIO35,
            },
            camera: CameraPins {
                lcd_cam: p.LCD_CAM,
                dma: p.DMA_CH1,
                pclk: p.GPIO45,
                href: p.GPIO38,
                vsync: p.GPIO46,
                d0: p.GPIO39,
                d1: p.GPIO40,
                d2: p.GPIO41,
                d3: p.GPIO42,
                d4: p.GPIO15,
                d5: p.GPIO16,
                d6: p.GPIO48,
                d7: p.GPIO47,
            },
            servo: ServoUartPins {
                uart: p.UART1,
                tx: p.GPIO6,
                rx: p.GPIO7,
            },
            wifi: p.WIFI,
            usb: p.USB_DEVICE,
            flash: p.FLASH,
            cpu_ctrl: p.CPU_CTRL,
            from_cpu_intr1: p.FROM_CPU_INTR1,
        }
    }
}
