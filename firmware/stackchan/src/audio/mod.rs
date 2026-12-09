//! Audio: ES7210 mic ADC, AW88298 speaker amp and the PCM hop.
//!
//! I2S0 runs at 16 kHz, 16-bit stereo with a 4.096 MHz MCLK (256 × fs).
//! ESP32-S3 TX/RX have separate BCLK/WS; CoreS3 shares one bus, so TX drives
//! the pins and RX slaves via `signal_loopback`. TX streams so BCLK/WS never
//! stop while audio is wanted; `audio=false` parks DMA then sleeps the codecs.
//! RX is one-shot 20 ms frames. Mic is downmixed to mono PCM16;
//! the speaker duplicates mono into both slots. Uplink is muted while PTT is
//! on. ES7210 SDP `0x11` must be 16-bit I2S (`0x60`).
//! One-shot RX still glitches sample 0 of most frames; `rx_until_park` replaces it.
//! Speaker TX must not loop a 20 ms PCM frame: that double-plays transients.
//! Stream TX raises `TotalEof` (HAL error) if descriptors run out; TX must
//! keep ≥40 ms queued and must not block waiting for hop PCM while DMA
//! is already low.

mod codecs;

use alloc::boxed::Box;
use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use embassy_futures::select::{Either, Either3, select, select3};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::{Channel, TryReceiveError};
use embassy_sync::mutex::Mutex as AsyncMutex;
use embassy_sync::pubsub::PubSubChannel;
use embassy_sync::watch::{Receiver, Watch};
use embassy_time::{Duration, Timer};
use esp_hal::Async;
use esp_hal::delay::Delay;
use esp_hal::dma::{DmaRxBuf, DmaTxStreamBuf};
use esp_hal::i2s::master::{
    Channels, DataFormat, I2s, I2sRx, I2sRxDmaTransfer, I2sTx, I2sTxDmaTransfer, TdmConfig,
};
use esp_hal::time::Rate;
use esp_hal::{dma_rx_buffer, dma_tx_stream_buffer};
use esp_println::println;

use crate::bsp::{AudioPins, BoardI2c};

pub use codecs::CodecError;

pub const SAMPLE_RATE_HZ: u32 = 16_000;
pub const CHUNK_BYTES: usize = 640; // 20 ms of mono PCM16
const STEREO_CHUNK_BYTES: usize = CHUNK_BYTES * 2;
const RX_FRAME_BYTES: usize = STEREO_CHUNK_BYTES;
/// 80 ms of stereo at 5 ms DMA chunks. Four descriptors is the stream-TX minimum.
const TX_STREAM_BYTES: usize = STEREO_CHUNK_BYTES * 4;
const TX_CHUNK_BYTES: usize = STEREO_CHUNK_BYTES / 4;
/// Pad silence only when queued audio drops below this. Above it, wait for hop
/// PCM so a late 20 ms frame does not insert a gap.
const TX_WATERMARK_BYTES: usize = STEREO_CHUNK_BYTES * 2;
const DMA_PARK_TIMEOUT: Duration = Duration::from_millis(500);
const CODEC_CLOCK_SETTLE: Duration = Duration::from_millis(30);

type RxTransfer = I2sRxDmaTransfer<'static, Async, DmaRxBuf>;
type TxTransfer = I2sTxDmaTransfer<'static, Async, DmaTxStreamBuf>;
type DmaCmd = Watch<CriticalSectionRawMutex, bool, 2>;
type DmaCmdRx = Receiver<'static, CriticalSectionRawMutex, bool, 2>;
type UplinkPub =
    embassy_sync::pubsub::Publisher<'static, CriticalSectionRawMutex, [u8; CHUNK_BYTES], 8, 4, 1>;

pub struct Audio {
    first_rx: RxTransfer,
    first_tx: TxTransfer,
}

static UPLINK: PubSubChannel<CriticalSectionRawMutex, [u8; CHUNK_BYTES], 8, 4, 1> =
    PubSubChannel::new();
static DOWNLINK: Channel<CriticalSectionRawMutex, [u8; CHUNK_BYTES], 4> = Channel::new();
static PTT_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static AUDIO_READY: AtomicBool = AtomicBool::new(false);
static WANTED: AtomicBool = AtomicBool::new(false);
static DMA_PARKED: AtomicBool = AtomicBool::new(false);
static DMA_CMD: DmaCmd = Watch::new();
static GATE: AsyncMutex<CriticalSectionRawMutex, ()> = AsyncMutex::new(());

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
pub fn setup(pins: AudioPins) -> Result<Audio, &'static str> {
    let config = TdmConfig::new_tdm_philips()
        .with_sample_rate(Rate::from_hz(SAMPLE_RATE_HZ))
        .with_data_format(DataFormat::Data16Channel16)
        .with_channels(Channels::STEREO)
        .with_signal_loopback(true);

    let i2s = I2s::new(pins.i2s, pins.dma, config).map_err(|_| "I2S0 config rejected")?;
    let i2s = i2s.with_mclk(pins.mclk).into_async();

    let rx = i2s.i2s_rx.with_din(pins.din).build();
    let tx = i2s
        .i2s_tx
        .with_bclk(pins.bclk)
        .with_ws(pins.ws)
        .with_dout(pins.dout)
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
    codecs::init_aw88298(i2c, delay)?;
    codecs::init_es7210(i2c, delay)?;
    AUDIO_READY.store(true, Ordering::Release);
    crate::hud::set_mic(true);
    Ok(())
}

pub async fn set_enabled(on: bool) -> Result<(), &'static str> {
    let _guard = GATE.lock().await;
    if on {
        if WANTED.load(Ordering::Acquire) {
            return Ok(());
        }
        DMA_CMD.sender().send(true);
        if !wait_dma_parked(false).await {
            println!("audio: DMA resume timed out");
            return Err("audio");
        }
        Timer::after(CODEC_CLOCK_SETTLE).await;
        let result = crate::bsp::i2c::with_i2c(|i2c| {
            let mut delay = Delay::new();
            codecs::init_aw88298(i2c, &mut delay)?;
            codecs::init_es7210(i2c, &mut delay)?;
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
            _ => {
                println!("audio: codec wake failed");
                DMA_CMD.sender().send(false);
                let _ = wait_dma_parked(true).await;
                Err("audio")
            }
        }
    } else {
        WANTED.store(false, Ordering::Release);
        force_ptt_off();
        crate::hud::set_audio_power(false);
        crate::hud::set_mic(false);
        if DMA_PARKED.load(Ordering::Acquire) && !AUDIO_READY.load(Ordering::Acquire) {
            return Ok(());
        }
        DMA_CMD.sender().send(false);
        if !wait_dma_parked(true).await {
            println!("audio: DMA park timed out");
            return Ok(());
        }
        let slept = crate::bsp::i2c::with_i2c(codecs::sleep_codecs).await;
        match slept {
            Ok(Ok(())) => AUDIO_READY.store(false, Ordering::Release),
            Ok(Err(error)) => println!("audio: codec sleep failed: {error:?}"),
            Err(_) => println!("audio: codec sleep i2c unavailable"),
        }
        Ok(())
    }
}

async fn wait_dma_parked(parked: bool) -> bool {
    embassy_time::with_timeout(DMA_PARK_TIMEOUT, async {
        while DMA_PARKED.load(Ordering::Acquire) != parked {
            Timer::after(Duration::from_millis(10)).await;
        }
    })
    .await
    .is_ok()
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
    let publisher = UPLINK.publisher().expect("uplink publisher slot");
    let mut rx_cmd = DMA_CMD.receiver().expect("audio DMA rx cmd");
    let mut tx_cmd = DMA_CMD.receiver().expect("audio DMA tx cmd");
    let mut rx_xfer = audio.first_rx;
    let mut tx_xfer = audio.first_tx;

    loop {
        let rx = rx_until_park(rx_xfer, &publisher, &mut rx_cmd);
        let tx = tx_until_park(tx_xfer, &mut tx_cmd);
        let parked = match embassy_futures::join::join(rx, tx).await {
            (Ok(rx), Ok(tx)) => Some((rx, tx)),
            _ => {
                DMA_CMD.sender().send(false);
                None
            }
        };
        let Some(((rx, rx_buf), (tx, mut tx_buf))) = parked else {
            DMA_PARKED.store(true, Ordering::Release);
            println!("audio: DMA stopped permanently");
            core::future::pending::<()>().await;
            return;
        };
        DMA_PARKED.store(true, Ordering::Release);
        println!("audio: I2S parked");
        let _ = rx_cmd.get_and(|on| *on).await;
        tx_buf.push_with(|buf| {
            buf.fill(0);
            buf.len()
        });
        match (rx.read(rx_buf), tx.write(tx_buf)) {
            (Ok(next_rx), Ok(next_tx)) => {
                rx_xfer = next_rx;
                tx_xfer = next_tx;
                DMA_PARKED.store(false, Ordering::Release);
                println!("audio: I2S running");
            }
            _ => {
                println!("audio: DMA resume failed");
                core::future::pending::<()>().await;
                return;
            }
        }
    }
}

async fn rx_until_park(
    mut transfer: RxTransfer,
    publisher: &UplinkPub,
    cmd: &mut DmaCmdRx,
) -> Result<(I2sRx<'static, Async>, DmaRxBuf), ()> {
    loop {
        if cmd.try_get() == Some(false) {
            return Ok(transfer.stop());
        }
        match select(transfer.wait_for_done_async(), cmd.get_and(|on| !*on)).await {
            Either::First(result) => {
                if result.is_err() {
                    println!("audio: RX DMA error");
                }
                let (i2s, buffer) = transfer.stop();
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
                if cmd.try_get() == Some(false) {
                    return Ok((i2s, buffer));
                }
                transfer = match i2s.read(buffer) {
                    Ok(transfer) => transfer,
                    Err(_) => {
                        println!("audio: RX restart failed");
                        DMA_CMD.sender().send(false);
                        return Err(());
                    }
                };
            }
            Either::Second(_) => return Ok(transfer.stop()),
        }
    }
}

async fn tx_until_park(
    mut transfer: TxTransfer,
    cmd: &mut DmaCmdRx,
) -> Result<(I2sTx<'static, Async>, DmaTxStreamBuf), ()> {
    let mut pending = Box::new([0u8; RX_FRAME_BYTES]);
    let mut off = 0usize;
    let mut len = 0usize;
    loop {
        if cmd.try_get() == Some(false) {
            return Ok(transfer.stop());
        }
        if transfer.is_done() {
            match restart_tx(transfer) {
                Ok(next) => {
                    transfer = next;
                    off = 0;
                    len = 0;
                    continue;
                }
                Err(()) => {
                    DMA_CMD.sender().send(false);
                    return Err(());
                }
            }
        }

        if off >= len {
            off = 0;
            len = 0;
            let queued = TX_STREAM_BYTES.saturating_sub(transfer.available_bytes());
            if ptt_active() {
                match drain_downlink() {
                    Ok(mono) => {
                        mono_to_stereo(&mono, pending.as_mut());
                        len = RX_FRAME_BYTES;
                    }
                    Err(_) if queued >= TX_WATERMARK_BYTES => {
                        match select3(
                            DOWNLINK.receive(),
                            transfer.wait_for_available_async(),
                            cmd.get_and(|on| !*on),
                        )
                        .await
                        {
                            Either3::First(mono) => {
                                mono_to_stereo(&mono, pending.as_mut());
                                len = RX_FRAME_BYTES;
                            }
                            Either3::Second(Ok(())) => continue,
                            Either3::Second(Err(_)) => match restart_tx(transfer) {
                                Ok(next) => {
                                    transfer = next;
                                    continue;
                                }
                                Err(()) => {
                                    DMA_CMD.sender().send(false);
                                    return Err(());
                                }
                            },
                            Either3::Third(_) => return Ok(transfer.stop()),
                        }
                    }
                    Err(_) => {}
                }
            }
            if len == 0 {
                if transfer.available_bytes() == 0 {
                    match select(transfer.wait_for_available_async(), cmd.get_and(|on| !*on)).await
                    {
                        Either::First(Ok(())) => continue,
                        Either::First(Err(_)) => match restart_tx(transfer) {
                            Ok(next) => {
                                transfer = next;
                                continue;
                            }
                            Err(()) => {
                                DMA_CMD.sender().send(false);
                                return Err(());
                            }
                        },
                        Either::Second(_) => return Ok(transfer.stop()),
                    }
                }
                pending[..TX_CHUNK_BYTES].fill(0);
                len = TX_CHUNK_BYTES;
            }
        }

        let n = transfer.push(&pending[off..len]);
        if n == 0 {
            match select(transfer.wait_for_available_async(), cmd.get_and(|on| !*on)).await {
                Either::First(Ok(())) => continue,
                Either::First(Err(_)) => match restart_tx(transfer) {
                    Ok(next) => {
                        transfer = next;
                        off = 0;
                        len = 0;
                        continue;
                    }
                    Err(()) => {
                        DMA_CMD.sender().send(false);
                        return Err(());
                    }
                },
                Either::Second(_) => return Ok(transfer.stop()),
            }
        }
        off += n;
    }
}

fn restart_tx(transfer: TxTransfer) -> Result<TxTransfer, ()> {
    println!("audio: TX DMA underrun, restarting");
    let (i2s, mut buf) = transfer.stop();
    buf.push_with(|bytes| {
        bytes.fill(0);
        bytes.len()
    });
    match i2s.write(buf) {
        Ok(next) => Ok(next),
        Err(_) => {
            println!("audio: TX restart failed");
            Err(())
        }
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
