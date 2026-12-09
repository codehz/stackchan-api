//! GC0308 capture, YUV422 → JPEG, and the shared latest-frame slot.
//!
//! Capture runs on the second core on a slave-mode LCD_CAM receiver. The
//! GDMA bounces through a small internal-SRAM ring buffer; the capture
//! thread copies each completed line out to the PSRAM scratch buffer while
//! the sensor keeps streaming. Each frame is then baseline-JPEG encoded and
//! the newest JPEG is published for the UDP hop.
//!
//! The sensor streams YUV422 (YUYV) rather than RGB565: JPEG is YCbCr, so
//! encoding from the sensor's own Y/Cb/Cr skips both the RGB565→RGB888
//! expansion (≈166 ms for VGA) and the encoder's RGB→YCbCr conversion. It
//! also halves the PSRAM buffer traffic.
//!
//! The DMA must not land directly in PSRAM: on the ESP32-S3 the GDMA loses
//! bytes to PSRAM under concurrent cache/Wi-Fi traffic, which shifts the
//! pixel byte stream and produces the "rainbow band" capture glitches.
//! Internal SRAM absorbs those bus stalls (the same workaround esp32-camera
//! uses for `CONFIG_CAMERA_PSRAM_DMA=n`).
//!
//! Live path is QVGA JPEG q60, paced by [`CAPTURE_INTERVAL`]. A `still` shot
//! pauses DMA, retargets the sensor window at VGA (GC0308 1:1 subsample; PCLK
//! stays at half rate), encodes one 640×480 frame at q95, then restores the
//! live resolution. [`Size`] selects the live mode; select it while capture is
//! parked ([`set_enabled(false)`]) so the capture thread can resize its
//! scratch buffers before the sensor is re-initialised.
//!
//! Hop `media camera=false` parks DMA. After a long park the sensor NACKs
//! SCCB until AXP `LDO_ONOFF` is rewritten (backlight + ALDO3). A failed
//! probe then pulses ALDO3 once.

pub mod gc0308;

mod gc0308_regs;

use alloc::sync::Arc;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use critical_section::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::mutex::Mutex as AsyncMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration as WaitDuration, Timer};
use esp_hal::dma::aligned::DmaAlignedMut;
use esp_hal::dma::{DmaDescriptor, DmaRxStreamBuf};
use esp_hal::lcd_cam::cam::{Camera, Config as CamConfig, EofMode};
use esp_hal::lcd_cam::{ByteOrder, LcdCam};
use esp_hal::peripherals::{CPU_CTRL, FROM_CPU_INTR1};
use esp_hal::system::Stack;
use esp_hal::time::{Duration, Instant, Rate};
use esp_println::println;
use esp_rtos::CurrentThreadHandle;
use jpeg_encoder::{Encoder, ImageBuffer, JpegColorType, SamplingFactor};
use static_cell::ConstStaticCell;

use crate::bsp;
use crate::hud;
/// Private stack for the core-1 capture/encode loop. q95 still JPEG needs
/// more than the live q60 path.
static CAMERA_STACK: ConstStaticCell<Stack<{ 48 * 1024 }>> = ConstStaticCell::new(Stack::new());

/// Capture resolution. The sensor window stays 648×488; VGA is the GC0308
/// 1:1 subsample and also halves PCLK (the full-rate stream outruns the
/// internal-SRAM → PSRAM copy).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Size {
    Qvga,
    Vga,
}

impl Size {
    pub const fn width(self) -> usize {
        match self {
            Self::Qvga => 320,
            Self::Vga => 640,
        }
    }

    pub const fn height(self) -> usize {
        match self {
            Self::Qvga => 240,
            Self::Vga => 480,
        }
    }

    const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Vga,
            _ => Self::Qvga,
        }
    }
}

static SIZE: AtomicU8 = AtomicU8::new(Size::Qvga as u8);

pub fn size() -> Size {
    Size::from_u8(SIZE.load(Ordering::Acquire))
}

/// Selects the capture size for the next sensor init. Park capture first:
/// the capture thread resizes its RGB scratch buffer on wake.
pub fn set_size(size: Size) {
    SIZE.store(size as u8, Ordering::Release);
}

const JPEG_QUALITY: u8 = 60;
const STILL_QUALITY: u8 = 95;
/// Large enough for a VGA q95 still without a reallocation mid-encode.
const JPEG_CAPACITY: usize = 512 * 1024;
/// Minimum spacing between live captures. Still shots skip this pace.
const CAPTURE_INTERVAL: Duration = Duration::from_millis(100);
/// Bounce chunk size and count in internal SRAM. VGA streams ~4× the QVGA
/// byte rate; the ring must absorb CPU/PSRAM stalls for a few milliseconds or
/// GDMA hits DescriptorEmpty and stops (no further vsync EOF).
const BOUNCE_CHUNK_BYTES: usize = 2048;
const BOUNCE_DESCRIPTORS: usize = 32;
const BOUNCE_BYTES: usize = BOUNCE_DESCRIPTORS * BOUNCE_CHUNK_BYTES;
const CAPTURE_TIMEOUT: Duration = Duration::from_millis(3000);
const PIXEL_CLOCK_HZ: u32 = 20_000_000;

pub type CameraPeripherals = crate::bsp::CameraPins;

struct LatestFrame {
    seq: u32,
    jpeg: Arc<alloc::vec::Vec<u8>>,
}

#[derive(Clone, Copy)]
enum CamJob {
    Enable(bool),
    Still,
}

static LATEST: Mutex<RefCell<Option<LatestFrame>>> = Mutex::new(RefCell::new(None));
/// Set on every publish. The link task awaits it instead of polling, so a
/// new frame is sent as soon as it is encoded.
static FRAME_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static WANTED: AtomicBool = AtomicBool::new(false);
static CAPTURING: AtomicBool = AtomicBool::new(false);
static PAUSED: AtomicBool = AtomicBool::new(false);
static STILL: AtomicBool = AtomicBool::new(false);
/// Serialises hop/serial callers so one job is in flight on [`control_task`].
static GATE: AsyncMutex<CriticalSectionRawMutex, ()> = AsyncMutex::new(());
static JOBS: Channel<CriticalSectionRawMutex, CamJob, 1> = Channel::new();
static ACKS: Channel<CriticalSectionRawMutex, Result<(), &'static str>, 1> = Channel::new();
static RAILED: AtomicBool = AtomicBool::new(false);
/// Resolution used by the in-flight still shot; live capture uses [`SIZE`].
static STILL_SIZE: AtomicU8 = AtomicU8::new(Size::Vga as u8);
static STILL_DONE: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// Resolution the sensor is currently programmed for.
static SENSOR_SIZE: AtomicU8 = AtomicU8::new(Size::Qvga as u8);

pub fn wanted() -> bool {
    WANTED.load(Ordering::Acquire)
}

pub fn clear_latest() {
    critical_section::with(|cs| *LATEST.borrow_ref_mut(cs) = None);
}

fn sensor_size() -> Size {
    Size::from_u8(SENSOR_SIZE.load(Ordering::Acquire))
}

async fn with_cam<R>(
    op: impl FnOnce(&mut bsp::BoardI2c) -> Result<R, gc0308::Gc0308Error>,
) -> Result<R, &'static str> {
    match bsp::i2c::with_i2c(op).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => {
            println!("camera: gc0308 {error:?}");
            Err("camera")
        }
        Err(error) => {
            println!("camera: i2c failed: {error:?}");
            Err("camera")
        }
    }
}

async fn probe_chip_id() -> Result<(), &'static str> {
    match with_cam(gc0308::probe_id).await {
        Ok(id) if id == gc0308::CHIP_ID => Ok(()),
        Ok(id) => {
            println!("camera: chip id {id:#04x}, want {:#04x}", gc0308::CHIP_ID);
            Err("camera")
        }
        Err(_) => {
            println!("camera: chip id NACK");
            Err("camera")
        }
    }
}

async fn init_sensor(size: Size) -> Result<(), &'static str> {
    Timer::after(WaitDuration::from_millis(gc0308::POWER_ON_DELAY_MS as u64)).await;
    probe_chip_id().await?;
    with_cam(gc0308::soft_reset).await?;
    Timer::after(WaitDuration::from_millis(
        gc0308::SOFT_RESET_DELAY_MS as u64,
    ))
    .await;
    with_cam(gc0308::apply_defaults).await?;
    Timer::after(WaitDuration::from_millis(gc0308::DEFAULTS_SETTLE_MS as u64)).await;
    with_cam(|i2c| gc0308::configure_stream(i2c, size == Size::Vga)).await?;
    SENSOR_SIZE.store(size as u8, Ordering::Release);
    Ok(())
}

/// Retarget the running sensor at another resolution without the ~300 ms
/// reset/settle of [`init_sensor`]; fall back to a full init on failure.
async fn switch_sensor(size: Size) -> Result<(), &'static str> {
    if sensor_size() == size {
        return Ok(());
    }
    match with_cam(|i2c| gc0308::set_size(i2c, size == Size::Vga)).await {
        Ok(()) => {
            SENSOR_SIZE.store(size as u8, Ordering::Release);
            Ok(())
        }
        Err(_) => {
            println!("camera: gc0308 switch failed, full init");
            init_sensor(size).await
        }
    }
}

async fn recover_rail() -> Result<(), &'static str> {
    // Off/on resets a wedged SCCB slave. Drop the I²C lock between edges.
    if with_cam(|i2c| bsp::set_camera_rail(i2c, false).map_err(gc0308::Gc0308Error::from))
        .await
        .is_err()
    {
        println!("camera: rail off failed");
        return Err("camera");
    }
    Timer::after(WaitDuration::from_millis(300)).await;
    if with_cam(|i2c| bsp::set_camera_rail(i2c, true).map_err(gc0308::Gc0308Error::from))
        .await
        .is_err()
    {
        println!("camera: rail on failed");
        return Err("camera");
    }
    Ok(())
}

/// Enable/still SCCB runs here so the hop UDP loop is not blocked.
#[embassy_executor::task]
async fn control_task() {
    loop {
        match JOBS.receive().await {
            CamJob::Enable(on) => ACKS.send(do_enable(on).await).await,
            CamJob::Still => ACKS.send(do_still().await).await,
        }
    }
}

pub fn spawn(spawner: &embassy_executor::Spawner) {
    spawner.spawn(control_task().unwrap());
}

/// Start or park JPEG capture. Hello does not open the camera.
/// Wake reasserts AXP rails then inits; a failed probe pulses ALDO3 once.
pub async fn set_enabled(on: bool) -> Result<(), &'static str> {
    let _guard = GATE.lock().await;
    JOBS.send(CamJob::Enable(on)).await;
    ACKS.receive().await
}

async fn do_enable(on: bool) -> Result<(), &'static str> {
    if on {
        if WANTED.load(Ordering::Acquire) {
            hud::set_camera_power(true);
            PAUSED.store(false, Ordering::Release);
            return Ok(());
        }
        hud::activity();
        if let Err(error) = bsp::i2c::reassert_power_rails().await {
            println!("camera: rail reassert failed: {error:?}");
        }
        println!("camera: enable init size={:?}", size());
        if init_sensor(size()).await.is_err() {
            if !RAILED.swap(true, Ordering::AcqRel) {
                println!("camera: init failed, pulsing ALDO3");
                recover_rail().await?;
            }
            return Err("camera");
        }
        RAILED.store(false, Ordering::Release);
        WANTED.store(true, Ordering::Release);
        PAUSED.store(false, Ordering::Release);
        hud::set_camera_power(true);
        Ok(())
    } else {
        RAILED.store(false, Ordering::Release);
        let was_wanted = WANTED.load(Ordering::Acquire);
        let capturing = CAPTURING.load(Ordering::Acquire);
        WANTED.store(false, Ordering::Release);
        clear_latest();
        println!("camera: park wanted={was_wanted} capturing={capturing}");
        for _ in 0..25 {
            if !CAPTURING.load(Ordering::Acquire) {
                break;
            }
            Timer::after(WaitDuration::from_millis(20)).await;
        }
        if CAPTURING.load(Ordering::Acquire) {
            println!("camera: park still capturing after 500 ms");
        }
        hud::set_camera(false);
        hud::set_camera_power(false);
        Ok(())
    }
}

/// One VGA JPEG at still quality. Parks live DMA, re-initialises the sensor
/// at VGA, captures one 640×480 frame, restores the live resolution, and
/// resumes so WebRTC can continue.
pub async fn capture_still() -> Result<(), &'static str> {
    let _guard = GATE.lock().await;
    JOBS.send(CamJob::Still).await;
    ACKS.receive().await
}

async fn do_still() -> Result<(), &'static str> {
    let begun = Instant::now();
    println!("camera: still begin");
    if !WANTED.load(Ordering::Acquire) {
        println!("camera: still needs media on");
        return Err("camera");
    }
    pause_capture().await;
    let parked = begun.elapsed();
    // Stills are always VGA; live streaming keeps its own (usually QVGA)
    // mode. The sensor window is retargeted while DMA is parked (no reset)
    // and restored before live capture resumes.
    let live = size();
    let switch_live = live != Size::Vga;
    let mut switch_ms = 0u64;
    if switch_live {
        let at = Instant::now();
        if let Err(error) = switch_sensor(Size::Vga).await {
            resume_live();
            return Err(error);
        }
        switch_ms = at.elapsed().as_millis();
    }
    clear_latest();
    STILL_DONE.reset();
    STILL_SIZE.store(Size::Vga as u8, Ordering::Release);
    STILL.store(true, Ordering::Release);
    PAUSED.store(false, Ordering::Release);
    let finished = embassy_time::with_timeout(WaitDuration::from_secs(6), STILL_DONE.wait()).await;
    let shot_ms = begun.elapsed().as_millis();
    pause_capture().await;
    STILL.store(false, Ordering::Release);
    let mut restore_ms = 0u64;
    if switch_live {
        let at = Instant::now();
        if let Err(error) = switch_sensor(live).await {
            println!("camera: live restore failed: {error}");
            WANTED.store(false, Ordering::Release);
        }
        restore_ms = at.elapsed().as_millis();
    }
    resume_live();
    match finished {
        Ok(()) => {
            println!(
                "camera: still done total={}ms park={}ms switch={switch_ms}ms shot={shot_ms}ms restore={restore_ms}ms",
                begun.elapsed().as_millis(),
                parked.as_millis()
            );
            Ok(())
        }
        Err(_) => {
            println!("camera: still failed");
            Err("camera")
        }
    }
}

async fn pause_capture() {
    PAUSED.store(true, Ordering::Release);
    wait_idle().await;
}

fn resume_live() {
    if WANTED.load(Ordering::Acquire) {
        PAUSED.store(false, Ordering::Release);
    }
}

async fn wait_idle() {
    for _ in 0..150 {
        if !CAPTURING.load(Ordering::Acquire) {
            return;
        }
        Timer::after(WaitDuration::from_millis(20)).await;
    }
    println!("camera: wait capturing timeout");
}

/// Latest encoded frame: sequence number and a shared JPEG.
///
/// Only the `Arc` is cloned; the JPEG bytes are never copied while a client
/// is streaming, so no large memcpy runs inside the critical section.
pub fn latest() -> Option<(u32, Arc<alloc::vec::Vec<u8>>)> {
    critical_section::with(|cs| {
        LATEST
            .borrow_ref(cs)
            .as_ref()
            .map(|frame| (frame.seq, Arc::clone(&frame.jpeg)))
    })
}

/// Waits until a frame newer than the last publish is announced.
pub async fn wait_for_frame() {
    FRAME_SIGNAL.wait().await;
}

fn publish(seq: u32, jpeg: Arc<alloc::vec::Vec<u8>>) -> Option<Arc<alloc::vec::Vec<u8>>> {
    let previous =
        critical_section::with(|cs| LATEST.borrow_ref_mut(cs).replace(LatestFrame { seq, jpeg }));
    FRAME_SIGNAL.signal(());
    previous.map(|frame| frame.jpeg)
}

#[repr(align(64))]
struct BounceDescriptors([DmaDescriptor; BOUNCE_DESCRIPTORS]);

#[repr(align(64))]
struct BounceBuffer([u8; BOUNCE_BYTES]);

/// Starts the capture/encode loop on the second core so JPEG encoding
/// cannot stall the Wi-Fi and link tasks on core 0.
pub fn start(
    peripherals: CameraPeripherals,
    cpu_control: CPU_CTRL<'static>,
    int1: FROM_CPU_INTR1<'static>,
) {
    esp_rtos::start_second_core(cpu_control, int1, CAMERA_STACK.take(), move || {
        capture_thread(peripherals)
    });
}

fn capture_thread(peripherals: CameraPeripherals) -> ! {
    println!("camera: capture thread start");
    let config = CamConfig::default()
        .with_frequency(Rate::from_hz(PIXEL_CLOCK_HZ))
        .with_byte_order(ByteOrder::default())
        .with_eof_mode(EofMode::VsyncSignal);

    let lcd_cam = LcdCam::new(peripherals.lcd_cam);
    let camera = match Camera::new(lcd_cam.cam, peripherals.dma, config) {
        Ok(camera) => camera
            .with_pixel_clock(peripherals.pclk)
            .with_h_enable(peripherals.href)
            .with_vsync(peripherals.vsync)
            .with_data0(peripherals.d0)
            .with_data1(peripherals.d1)
            .with_data2(peripherals.d2)
            .with_data3(peripherals.d3)
            .with_data4(peripherals.d4)
            .with_data5(peripherals.d5)
            .with_data6(peripherals.d6)
            .with_data7(peripherals.d7),
        Err(error) => {
            println!("camera: LCD_CAM config rejected: {error:?}");
            hud::set_camera(false);
            park()
        }
    };

    let mut stream = match make_stream() {
        Ok(stream) => {
            println!("camera: dma ring {BOUNCE_BYTES}B/{BOUNCE_DESCRIPTORS} desc ready");
            stream
        }
        Err(error) => {
            println!("camera: DMA bounce allocation failed: {error:?}");
            hud::set_camera(false);
            park()
        }
    };

    let mut camera = camera;
    let mut raw = alloc::vec::Vec::new();
    let mut jpeg = alloc::vec::Vec::with_capacity(JPEG_CAPACITY);
    let mut seq = 0u32;
    let mut dropped = 0u32;
    let mut next_capture = Instant::now();
    let mut parked = true;
    let mut resume_at = Instant::now();
    let mut resume_drops = 0u32;
    let mut first_after_resume = false;

    loop {
        let still = STILL.load(Ordering::Acquire);
        if PAUSED.load(Ordering::Acquire) || (!WANTED.load(Ordering::Acquire) && !still) {
            if !parked {
                parked = true;
                println!("camera: dma park seq={seq} dropped={dropped}");
            }
            CAPTURING.store(false, Ordering::Release);
            // Deep idle is the common state; 5 Hz is enough to notice a
            // camera enable without keeping core 1 awake at 20 Hz.
            CurrentThreadHandle::get().delay_until(Instant::now() + Duration::from_millis(200));
            continue;
        }
        if parked {
            parked = false;
            resume_at = Instant::now();
            resume_drops = 0;
            first_after_resume = true;
            println!("camera: dma resume seq={seq} still={still}");
        }
        CAPTURING.store(true, Ordering::Release);

        let size = if still {
            Size::from_u8(STILL_SIZE.load(Ordering::Acquire))
        } else {
            size()
        };
        let width = size.width();
        let height = size.height();
        let frame_bytes = width * height * 2;
        if raw.len() < frame_bytes {
            raw.resize(frame_bytes, 0);
            println!("camera: raw scratch {}B for {width}x{height}", raw.len());
        }
        let quality = if still { STILL_QUALITY } else { JPEG_QUALITY };

        if !still {
            let now = Instant::now();
            if next_capture > now {
                CurrentThreadHandle::get().delay_until(next_capture);
            }
            next_capture = Instant::now() + CAPTURE_INTERVAL;
        }

        let capture_at = Instant::now();
        let deadline = Instant::now() + CAPTURE_TIMEOUT;
        let mut transfer = match camera.receive(stream) {
            Ok(transfer) => transfer,
            Err((error, returned_camera, returned_stream)) => {
                println!("camera: receive setup failed: {error:?}");
                camera = returned_camera;
                stream = returned_stream;
                continue;
            }
        };

        // Phase 1 drops the partial frame that was in flight when the DMA
        // was armed: the sensor free-runs, so the first bytes are an
        // arbitrary row. Wait for a vsync-only EOF, then start clean.
        // Phase 2 drains exactly one frame while the DMA keeps filling the
        // internal bounce ring. The YUV422 bytes are copied verbatim, so the
        // drain loop stays at memcpy speed for both sizes.
        let (filled, synced, skipped, sync_ms) = (|| {
            let mut skipped = 0usize;
            let mut synced = false;
            loop {
                let (chunk_len, eof) = {
                    let (chunk, eof) = transfer.peek_until_eof();
                    (chunk.len(), eof)
                };
                if chunk_len != 0 {
                    skipped += chunk_len;
                    transfer.consume(chunk_len);
                } else if eof {
                    transfer.consume(0);
                }
                if eof {
                    synced = true;
                    break;
                }
                if Instant::now() >= deadline {
                    return (0, synced, skipped, 0);
                }
                core::hint::spin_loop();
            }

            let sync_done = Instant::now();
            let mut filled = 0usize;
            while filled < frame_bytes {
                let take = {
                    let chunk = transfer.peek();
                    if chunk.is_empty() {
                        if Instant::now() >= deadline {
                            return (filled, synced, skipped, 0);
                        }
                        core::hint::spin_loop();
                        continue;
                    }
                    let take = core::cmp::min(chunk.len(), frame_bytes - filled);
                    // YUV422 needs no expansion: keep the DMA drain at
                    // memcpy speed and let the encoder read the raw pairs.
                    raw[filled..filled + take].copy_from_slice(&chunk[..take]);
                    take
                };
                if transfer.consume(take) != take {
                    return (filled, synced, skipped, 0);
                }
                filled += take;
            }
            (filled, synced, skipped, sync_done.elapsed().as_millis())
        })();

        let camera_stopped = transfer.is_done();
        let (returned_camera, returned_stream) = transfer.stop();
        camera = returned_camera;
        stream = returned_stream;
        let drain_ms = capture_at.elapsed().as_millis();

        if filled != frame_bytes {
            dropped = dropped.wrapping_add(1);
            resume_drops = resume_drops.wrapping_add(1);
            if resume_drops <= 5 || dropped == 1 || dropped.is_multiple_of(30) {
                println!(
                    "camera: capture resync (dropped={dropped} filled={filled} need={frame_bytes} synced={synced} skipped={skipped} stopped={camera_stopped} sync_ms={sync_ms} size={width}x{height} resume_drops={resume_drops} after={}ms)",
                    resume_at.elapsed().as_millis()
                );
            }
            continue;
        }

        let started = Instant::now();
        jpeg.clear();
        let mut encoder = Encoder::new(&mut jpeg, quality);
        if still {
            // Encoder::new picks 4:4:4 at q>=90; 4:2:0 is 2.25x fewer DCT
            // blocks and the chroma loss is invisible in a snapshot.
            encoder.set_sampling_factor(SamplingFactor::F_2_2);
        }
        match encoder.encode_image(Yuv422Image {
            data: &raw[..frame_bytes],
            width: width as u16,
            height: height as u16,
        }) {
            Ok(()) => {
                seq = seq.wrapping_add(1);
                let encoded_len = jpeg.len();
                let frame = Arc::new(core::mem::take(&mut jpeg));
                let previous = publish(seq, frame);
                jpeg = match previous {
                    Some(previous) => match Arc::try_unwrap(previous) {
                        Ok(mut buffer) => {
                            buffer.clear();
                            buffer
                        }
                        Err(shared) => {
                            drop(shared);
                            alloc::vec::Vec::with_capacity(JPEG_CAPACITY)
                        }
                    },
                    None => alloc::vec::Vec::with_capacity(JPEG_CAPACITY),
                };
                hud::set_camera(true);
                if still {
                    println!(
                        "camera: still seq={seq} jpeg={encoded_len}B {width}x{height} drain={drain_ms}ms encode={}us",
                        started.elapsed().as_micros()
                    );
                    STILL.store(false, Ordering::Release);
                    PAUSED.store(true, Ordering::Release);
                    STILL_DONE.signal(());
                } else if first_after_resume || seq == 1 || seq.is_multiple_of(30) {
                    println!(
                        "camera: seq={seq} jpeg={encoded_len}B {width}x{height} encode={}us resume={}ms drops={resume_drops}",
                        started.elapsed().as_micros(),
                        resume_at.elapsed().as_millis()
                    );
                    first_after_resume = false;
                    resume_drops = 0;
                }
            }
            Err(error) => {
                println!("camera: JPEG encode failed: {error:?}");
                hud::set_camera(false);
            }
        }
    }
}

fn park() -> ! {
    loop {
        CurrentThreadHandle::get().delay_until(Instant::now() + Duration::from_secs(3600));
    }
}

fn make_stream() -> Result<DmaRxStreamBuf, esp_hal::dma::DmaBufError> {
    // `ConstStaticCell` builds both arrays in place: a `[0; 64 KiB]` temporary
    // would overflow the capture thread's 48 KiB stack before `make_stream`
    // could log anything.
    static DESCRIPTORS: ConstStaticCell<BounceDescriptors> = ConstStaticCell::new(
        BounceDescriptors([const { DmaDescriptor::EMPTY }; BOUNCE_DESCRIPTORS]),
    );
    static BUFFER: ConstStaticCell<BounceBuffer> =
        ConstStaticCell::new(BounceBuffer([0; BOUNCE_BYTES]));
    let descriptors = DESCRIPTORS.take();
    let buffer = BUFFER.take();
    let descriptors = unsafe { DmaAlignedMut::new_unchecked(&mut descriptors.0[..]) };
    let buffer = unsafe { DmaAlignedMut::new_unchecked(&mut buffer.0[..]) };
    DmaRxStreamBuf::new(descriptors, buffer)
}

/// YUV422 (YUYV: four bytes per pixel pair, `Y0 Cb Y1 Cr`) as a JPEG YCbCr
/// image source.
///
/// The GC0308 already streams YCbCr, so the encoder can read it directly and
/// skip both the RGB565→RGB888 expansion and its own RGB→YCbCr math.
struct Yuv422Image<'a> {
    data: &'a [u8],
    width: u16,
    height: u16,
}

impl ImageBuffer for Yuv422Image<'_> {
    fn get_jpeg_color_type(&self) -> JpegColorType {
        JpegColorType::Ycbcr
    }

    fn width(&self) -> u16 {
        self.width
    }

    fn height(&self) -> u16 {
        self.height
    }

    fn fill_buffers(&self, y: u16, buffers: &mut [alloc::vec::Vec<u8>; 4]) {
        let width = usize::from(self.width);
        let start = usize::from(y) * width * 2;
        let line = &self.data[start..start + width * 2];
        for pair in line.chunks_exact(4) {
            buffers[0].push(pair[0]);
            buffers[0].push(pair[2]);
            // One chroma sample covers the pair; 4:2:0 subsampling then takes
            // every other row, so the duplicate is never encoded twice.
            buffers[1].push(pair[1]);
            buffers[1].push(pair[1]);
            buffers[2].push(pair[3]);
            buffers[2].push(pair[3]);
        }
    }
}
