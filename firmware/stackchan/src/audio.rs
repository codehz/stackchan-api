//! Audio: ES7210 mic ADC, AW88298 speaker amp and the PCM hop.
//!
//! I2S0 runs at 16 kHz, 16-bit stereo with a 4.096 MHz MCLK (256 × fs).
//! ESP32-S3 TX/RX have separate BCLK/WS; CoreS3 shares one bus, so TX drives
//! the pins and RX slaves via `signal_loopback`. TX streams silence so BCLK/WS
//! never stop; RX is one-shot 20 ms frames. Mic is downmixed to mono PCM16;
//! the speaker duplicates mono into both slots. Uplink is muted while PTT is
//! on. ES7210 SDP `0x11` must be 16-bit I2S (`0x60`).
//! One-shot RX still glitches sample 0 of most frames; `rx_loop` replaces it.
//! Speaker TX must not loop a 20 ms PCM frame: that double-plays transients.

use alloc::boxed::Box;
use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicUsize, Ordering};

use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::{Channel, TryReceiveError};
use embassy_sync::pubsub::PubSubChannel;
use embassy_time::{Duration, Timer};
use embedded_hal::delay::DelayNs;
use esp_hal::Async;
use esp_hal::delay::Delay;
use esp_hal::dma::{DmaRxBuf, DmaTxStreamBuf};
use esp_hal::i2s::master::{
    Channels, DataFormat, I2s, I2sRxDmaTransfer, I2sTxDmaTransfer, TdmConfig,
};
use esp_hal::peripherals::{DMA_CH0, GPIO0, GPIO13, GPIO14, GPIO33, GPIO34, I2S0};
use esp_hal::time::Rate;
use esp_hal::{dma_rx_buffer, dma_tx_stream_buffer};
use esp_println::println;

use crate::bsp::BoardI2c;

pub const SAMPLE_RATE_HZ: u32 = 16_000;
pub const CHUNK_BYTES: usize = 640; // 20 ms of mono PCM16
const STEREO_CHUNK_BYTES: usize = CHUNK_BYTES * 2;
const RX_FRAME_BYTES: usize = STEREO_CHUNK_BYTES;
/// 40 ms of stereo at 5 ms DMA chunks. Four descriptors is the stream-TX minimum.
const TX_STREAM_BYTES: usize = STEREO_CHUNK_BYTES * 2;
const TX_CHUNK_BYTES: usize = STEREO_CHUNK_BYTES / 4;

type RxTransfer = I2sRxDmaTransfer<'static, Async, DmaRxBuf>;
type TxTransfer = I2sTxDmaTransfer<'static, Async, DmaTxStreamBuf>;

pub struct Audio {
    first_rx: RxTransfer,
    first_tx: TxTransfer,
}

static UPLINK: PubSubChannel<CriticalSectionRawMutex, [u8; CHUNK_BYTES], 8, 4, 1> =
    PubSubChannel::new();
static DOWNLINK: Channel<CriticalSectionRawMutex, [u8; CHUNK_BYTES], 4> = Channel::new();
static PTT_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static AUDIO_READY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static WANTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn ready() -> bool {
    AUDIO_READY.load(Ordering::Acquire)
}

pub fn wanted() -> bool {
    WANTED.load(Ordering::Acquire)
}

pub fn uplink_live() -> bool {
    ready() && wanted()
}

pub type UplinkSubscriber =
    embassy_sync::pubsub::Subscriber<'static, CriticalSectionRawMutex, [u8; CHUNK_BYTES], 8, 4, 1>;

pub fn subscribe() -> Option<UplinkSubscriber> {
    UPLINK.subscriber().ok()
}

pub fn ptt_begin() {
    PTT_ACTIVE.fetch_add(1, Ordering::AcqRel);
}

pub fn ptt_end() {
    let _ = PTT_ACTIVE.fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
        count.checked_sub(1)
    });
    while DOWNLINK.try_receive().is_ok() {}
}

pub fn ptt_active() -> bool {
    PTT_ACTIVE.load(Ordering::Acquire) > 0
}

/// Clears PTT state after a link drop; the next `ptt on` re-opens the gate.
pub fn force_ptt_off() {
    PTT_ACTIVE.store(0, Ordering::Release);
    while DOWNLINK.try_receive().is_ok() {}
}

pub fn send_downlink(bytes: &[u8]) -> bool {
    let mut sent = false;
    for chunk in bytes.chunks(CHUNK_BYTES) {
        let mut frame = [0u8; CHUNK_BYTES];
        frame[..chunk.len()].copy_from_slice(chunk);
        sent |= DOWNLINK.try_send(frame).is_ok();
    }
    sent
}

pub fn drain_downlink() -> Result<[u8; CHUNK_BYTES], TryReceiveError> {
    DOWNLINK.try_receive()
}

/// Builds I2S0, routes BCLK/WS from TX, and starts streaming TX + one-shot RX
/// DMA so MCLK/BCLK/WS run before the codecs are touched over I²C.
pub fn setup(
    i2s: I2S0<'static>,
    dma: DMA_CH0<'static>,
    mclk: GPIO0<'static>,
    bclk: GPIO34<'static>,
    ws: GPIO33<'static>,
    din: GPIO14<'static>,
    dout: GPIO13<'static>,
) -> Result<Audio, &'static str> {
    let config = TdmConfig::new_tdm_philips()
        .with_sample_rate(Rate::from_hz(SAMPLE_RATE_HZ))
        .with_data_format(DataFormat::Data16Channel16)
        .with_channels(Channels::STEREO)
        .with_signal_loopback(true);

    let i2s = I2s::new(i2s, dma, config).map_err(|_| "I2S0 config rejected")?;
    let i2s = i2s.with_mclk(mclk).into_async();

    let rx = i2s.i2s_rx.with_din(din).build();
    let tx = i2s
        .i2s_tx
        .with_bclk(bclk)
        .with_ws(ws)
        .with_dout(dout)
        .build();

    let rx_buf = dma_rx_buffer!(RX_FRAME_BYTES).map_err(|_| "RX buffer setup failed")?;
    let mut tx_buf = dma_tx_stream_buffer!(TX_STREAM_BYTES, TX_CHUNK_BYTES);
    tx_buf.push_with(|buf| {
        buf.fill(0);
        buf.len()
    });

    let first_rx = rx.read(rx_buf).map_err(|_| "I2S RX DMA start failed")?;
    let first_tx = tx.write(tx_buf).map_err(|_| "I2S TX DMA start failed")?;

    Ok(Audio { first_rx, first_tx })
}

/// Initialises both codecs over blocking I²C. Must run after [`setup`].
pub fn init_codecs(i2c: &mut BoardI2c, delay: &mut Delay) -> Result<(), CodecError> {
    init_aw88298(i2c, delay)?;
    init_es7210(i2c, delay)?;
    AUDIO_READY.store(true, Ordering::Release);
    crate::hud::set_mic(true);
    Ok(())
}

pub async fn set_enabled(on: bool) -> Result<(), &'static str> {
    if on {
        if WANTED.load(Ordering::Acquire) {
            return Ok(());
        }
        let result = crate::bsp::i2c::with_i2c(|i2c| {
            let mut delay = Delay::new();
            init_es7210(i2c, &mut delay)?;
            init_aw88298(i2c, &mut delay)?;
            Ok::<(), CodecError>(())
        })
        .await;
        match result {
            Ok(Ok(())) => {
                WANTED.store(true, Ordering::Release);
                AUDIO_READY.store(true, Ordering::Release);
                crate::hud::set_mic(true);
                crate::hud::set_audio_power(true);
                Ok(())
            }
            _ => Err("audio"),
        }
    } else {
        WANTED.store(false, Ordering::Release);
        // Shared I2S: do not clock-gate ES7210/AW88298 or TX DMA dies.
        crate::hud::set_audio_power(false);
        Ok(())
    }
}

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

fn init_es7210(i2c: &mut BoardI2c, delay: &mut Delay) -> Result<(), CodecError> {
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

fn init_aw88298(i2c: &mut BoardI2c, delay: &mut Delay) -> Result<(), CodecError> {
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

/// Keeps the audio future out of embassy's `Send` requirement, like HTTP.
struct SendFuture(Pin<Box<dyn Future<Output = ()>>>);

// SAFETY: the future is owned and polled exclusively by one core-0 task.
unsafe impl Send for SendFuture {}

#[embassy_executor::task]
async fn audio_runner(future: SendFuture) {
    future.0.await;
}

pub fn spawn(spawner: &embassy_executor::Spawner, audio: Audio) {
    let future = Box::pin(async move { run(audio).await });
    spawner.spawn(audio_runner(SendFuture(future)).unwrap());
}

async fn run(audio: Audio) {
    let Audio { first_rx, first_tx } = audio;
    let publisher = UPLINK.publisher().expect("uplink publisher slot");
    let (_, _) =
        embassy_futures::join::join(rx_loop(first_rx, &publisher), tx_loop(first_tx)).await;
}

async fn rx_loop(
    first_transfer: RxTransfer,
    publisher: &embassy_sync::pubsub::Publisher<
        'static,
        CriticalSectionRawMutex,
        [u8; CHUNK_BYTES],
        8,
        4,
        1,
    >,
) {
    let mut transfer = first_transfer;

    loop {
        let (result, i2s, buffer) = transfer.wait_async().await;
        if result.is_err() {
            println!("audio: RX DMA error");
        }

        if wanted() && !ptt_active() {
            let stereo = buffer.as_slice();
            let mut mono = [0u8; CHUNK_BYTES];
            downmix(stereo, &mut mono);
            // One-shot I2S RX corrupts the first stereo slot of most DMA buffers
            // even when TX clocks keep running (`reset_rx` on each restart).
            if CHUNK_BYTES >= 4 {
                mono[0] = mono[2];
                mono[1] = mono[3];
            }
            let _ = publisher.try_publish(mono);
        }

        transfer = match i2s.read(buffer) {
            Ok(transfer) => transfer,
            Err(_) => {
                println!("audio: RX restart failed");
                Timer::after(Duration::from_millis(50)).await;
                return;
            }
        };
    }
}

async fn tx_loop(mut transfer: TxTransfer) {
    let mut pending = Box::new([0u8; RX_FRAME_BYTES]);
    let mut off = 0usize;
    let mut len = 0usize;
    loop {
        if transfer.wait_for_available_async().await.is_err() {
            println!("audio: TX DMA underrun, restarting");
            let (i2s, mut buf) = transfer.stop();
            buf.push_with(|bytes| {
                bytes.fill(0);
                bytes.len()
            });
            match i2s.write(buf) {
                Ok(next) => {
                    transfer = next;
                    off = 0;
                    len = 0;
                    continue;
                }
                Err(_) => {
                    println!("audio: TX restart failed");
                    return;
                }
            }
        }
        if off >= len {
            off = 0;
            len = 0;
            if ptt_active() {
                let mono = match drain_downlink() {
                    Ok(mono) => Some(mono),
                    Err(_) => {
                        match select(DOWNLINK.receive(), Timer::after(Duration::from_millis(15)))
                            .await
                        {
                            Either::First(mono) => Some(mono),
                            Either::Second(()) => None,
                        }
                    }
                };
                if let Some(mono) = mono {
                    mono_to_stereo(&mono, pending.as_mut());
                    len = RX_FRAME_BYTES;
                }
            }
            if len == 0 {
                pending[..TX_CHUNK_BYTES].fill(0);
                len = TX_CHUNK_BYTES;
            }
        }
        let n = transfer.push(&pending[off..len]);
        if n == 0 {
            Timer::after(Duration::from_millis(1)).await;
            continue;
        }
        off += n;
    }
}

fn downmix(stereo: &[u8], mono: &mut [u8]) {
    for (frame, output) in stereo.chunks_exact(4).zip(mono.chunks_exact_mut(2)) {
        let left = i16::from_le_bytes([frame[0], frame[1]]) as i32;
        let right = i16::from_le_bytes([frame[2], frame[3]]) as i32;
        let mixed = ((left + right) / 2) as i16;
        output.copy_from_slice(&mixed.to_le_bytes());
    }
}

fn mono_to_stereo(mono: &[u8], out: &mut [u8]) {
    for (sample, frame) in mono.chunks_exact(2).zip(out.chunks_exact_mut(4)) {
        frame[0] = sample[0];
        frame[1] = sample[1];
        frame[2] = sample[0];
        frame[3] = sample[1];
    }
}
