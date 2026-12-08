//! GC0308 capture, RGB565 → JPEG, and the shared latest-frame slot.
//!
//! Capture runs on the second core on a slave-mode LCD_CAM receiver. The
//! GDMA bounces through a small internal-SRAM ring buffer; the capture
//! thread copies each completed line out to the RGB888 scratch buffer in
//! PSRAM while the sensor keeps streaming. Each frame is then baseline-JPEG
//! encoded and the newest JPEG is published for the UDP hop.
//!
//! The DMA must not land directly in PSRAM: on the ESP32-S3 the GDMA loses
//! bytes to PSRAM under concurrent cache/Wi-Fi traffic, which shifts the
//! RGB565 byte stream and produces the "rainbow band" capture glitches.
//! Internal SRAM absorbs those bus stalls (the same workaround esp32-camera
//! uses for `CONFIG_CAMERA_PSRAM_DMA=n`).
//!
//! The loop is paced by [`CAPTURE_INTERVAL`]: each capture re-arms the DMA,
//! so the frames the sensor produces while the previous frame is being
//! encoded never cost anything. Lowering the publish rate this way keeps
//! PSRAM/cache traffic and Wi-Fi airtime free for control requests.

pub mod gc0308;

mod gc0308_regs;

use alloc::sync::Arc;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};
use critical_section::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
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
use jpeg_encoder::{ColorType, Encoder};
use static_cell::{ConstStaticCell, StaticCell};

use crate::bsp;
use crate::hud;
/// Private stack for the core-1 capture/encode loop.
static CAMERA_STACK: ConstStaticCell<Stack<{ 32 * 1024 }>> = ConstStaticCell::new(Stack::new());

pub const FRAME_WIDTH: usize = 320;
pub const FRAME_HEIGHT: usize = 240;
const FRAME_BYTES: usize = FRAME_WIDTH * FRAME_HEIGHT * 2;
const RGB_BYTES: usize = FRAME_WIDTH * FRAME_HEIGHT * 3;
const JPEG_QUALITY: u8 = 60;
/// Minimum spacing between captures. GC0308 free-runs at ~30 fps; arming the
/// DMA less often drops the surplus frames before they cost anything. JPEG
/// encoding (~90 ms) is the current limiter; this keeps a faster encoder
/// inside the design's 5–12 fps band.
const CAPTURE_INTERVAL: Duration = Duration::from_millis(100);
/// One bounce descriptor holds exactly one QVGA RGB565 line. Keeping the
/// descriptor size line-aligned means the vsync EOF lands on a line
/// boundary, so a frame resync never leaves a partial line behind.
const LINE_BYTES: usize = FRAME_WIDTH * 2;
/// 24 lines of internal-SRAM bounce space absorb arbitration stalls while
/// the CPU copies completed lines out to PSRAM.
const BOUNCE_DESCRIPTORS: usize = 24;
const BOUNCE_BYTES: usize = BOUNCE_DESCRIPTORS * LINE_BYTES;
/// A capture that does not complete within this window is abandoned and
/// retried; the sensor frame period is ~33 ms.
const CAPTURE_TIMEOUT: Duration = Duration::from_millis(500);
const PIXEL_CLOCK_HZ: u32 = 20_000_000;

pub type CameraPeripherals = crate::bsp::CameraPins;

struct LatestFrame {
    seq: u32,
    jpeg: Arc<alloc::vec::Vec<u8>>,
}

static LATEST: Mutex<RefCell<Option<LatestFrame>>> = Mutex::new(RefCell::new(None));
/// Set on every publish. The link task awaits it instead of polling, so a
/// new frame is sent as soon as it is encoded.
static FRAME_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static WANTED: AtomicBool = AtomicBool::new(false);
static CAPTURING: AtomicBool = AtomicBool::new(false);
static INITIALIZED: AtomicBool = AtomicBool::new(false);

pub fn wanted() -> bool {
    WANTED.load(Ordering::Acquire)
}

pub fn clear_latest() {
    critical_section::with(|cs| *LATEST.borrow_ref_mut(cs) = None);
}

/// Start or park JPEG capture. Do not cycle ALDO3: that NACKs GC0308.
pub async fn set_enabled(on: bool) -> Result<(), &'static str> {
    if on {
        if WANTED.load(Ordering::Acquire) {
            return Ok(());
        }
        if !INITIALIZED.load(Ordering::Acquire) {
            println!("camera: enable init");
            let init = bsp::i2c::with_i2c(|i2c| {
                let mut delay = esp_hal::delay::Delay::new();
                gc0308::init(i2c, &mut delay)
            })
            .await;
            match init {
                Ok(Ok(())) => INITIALIZED.store(true, Ordering::Release),
                Ok(Err(error)) => {
                    println!("camera: gc0308 init failed: {error:?}");
                    return Err("camera");
                }
                Err(error) => {
                    println!("camera: i2c failed: {error:?}");
                    return Err("camera");
                }
            }
        } else {
            println!(
                "camera: enable skip-init capturing={}",
                CAPTURING.load(Ordering::Acquire)
            );
        }
        WANTED.store(true, Ordering::Release);
        hud::set_camera_power(true);
        Ok(())
    } else {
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
        hud::set_camera_power(false);
        Ok(())
    }
}

/// Record the sensor initialization performed during boot.
pub fn mark_initialized(initialized: bool) {
    INITIALIZED.store(initialized, Ordering::Release);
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

    let stream = match make_stream() {
        Ok(stream) => stream,
        Err(()) => {
            println!("camera: DMA bounce buffer allocation failed");
            hud::set_camera(false);
            park()
        }
    };

    let mut camera = camera;
    let mut stream = stream;

    let mut rgb = alloc::vec![0u8; RGB_BYTES];
    let mut jpeg = alloc::vec::Vec::with_capacity(64 * 1024);
    let mut seq = 0u32;
    let mut dropped = 0u32;
    let mut next_capture = Instant::now();
    let mut parked = true;
    let mut resume_at = Instant::now();
    let mut resume_drops = 0u32;
    let mut first_after_resume = false;

    loop {
        if !WANTED.load(Ordering::Acquire) {
            if !parked {
                parked = true;
                println!("camera: dma park seq={seq} dropped={dropped}");
            }
            CAPTURING.store(false, Ordering::Release);
            // receive/stop must keep running while JPEG is parked. A long
            // unarmed gap makes the next live receive see no vsync
            // (filled=0 for the whole 3 s snapshot budget).
            let deadline = Instant::now() + Duration::from_millis(80);
            match camera.receive(stream) {
                Ok(mut transfer) => {
                    loop {
                        let (chunk_len, eof) = {
                            let (chunk, eof) = transfer.peek_until_eof();
                            (chunk.len(), eof)
                        };
                        if chunk_len != 0 {
                            transfer.consume(chunk_len);
                        } else if eof {
                            transfer.consume(0);
                        }
                        if eof || Instant::now() >= deadline {
                            break;
                        }
                        core::hint::spin_loop();
                    }
                    let (returned_camera, returned_stream) = transfer.stop();
                    camera = returned_camera;
                    stream = returned_stream;
                }
                Err((error, returned_camera, returned_stream)) => {
                    println!("camera: keepalive receive failed: {error:?}");
                    camera = returned_camera;
                    stream = returned_stream;
                }
            }
            CurrentThreadHandle::get().delay_until(Instant::now() + Duration::from_millis(50));
            continue;
        }
        if parked {
            parked = false;
            resume_at = Instant::now();
            resume_drops = 0;
            first_after_resume = true;
            println!("camera: dma resume seq={seq}");
        }
        CAPTURING.store(true, Ordering::Release);

        // Pace the sensor readout itself, not just the socket: the DMA is
        // left unarmed between captures, so surplus frames are never copied
        // out or encoded. The vsync resync is part of the period.
        let now = Instant::now();
        if next_capture > now {
            CurrentThreadHandle::get().delay_until(next_capture);
        }
        next_capture = Instant::now() + CAPTURE_INTERVAL;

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
        // Phase 2 copies exactly one frame into `rgb` while the DMA keeps
        // filling the internal bounce ring, which is what makes the capture
        // immune to PSRAM bus stalls.
        let filled = (|| {
            loop {
                let (chunk_len, eof) = {
                    let (chunk, eof) = transfer.peek_until_eof();
                    (chunk.len(), eof)
                };
                if chunk_len != 0 {
                    transfer.consume(chunk_len);
                } else if eof {
                    transfer.consume(0);
                }
                if eof {
                    break;
                }
                if Instant::now() >= deadline {
                    return 0;
                }
                core::hint::spin_loop();
            }

            let mut filled = 0usize;
            while filled < FRAME_BYTES {
                let take = {
                    let chunk = transfer.peek();
                    if chunk.is_empty() {
                        if Instant::now() >= deadline {
                            return 0;
                        }
                        core::hint::spin_loop();
                        continue;
                    }
                    let take = core::cmp::min(chunk.len(), FRAME_BYTES - filled);
                    // A line is 640 bytes, so a properly synced frame is
                    // even. Odd leftovers mean a short frame; resync.
                    if !take.is_multiple_of(2) {
                        return 0;
                    }
                    let out_start = filled / 2 * 3;
                    let out_end = out_start + take / 2 * 3;
                    rgb565_to_rgb888(&chunk[..take], &mut rgb[out_start..out_end]);
                    take
                };
                if transfer.consume(take) != take {
                    return 0;
                }
                filled += take;
            }
            filled
        })();

        let (returned_camera, returned_stream) = transfer.stop();
        camera = returned_camera;
        stream = returned_stream;

        if filled != FRAME_BYTES {
            dropped = dropped.wrapping_add(1);
            resume_drops = resume_drops.wrapping_add(1);
            if resume_drops <= 5 || dropped == 1 || dropped.is_multiple_of(30) {
                println!(
                    "camera: capture resync (dropped={dropped} filled={filled} resume_drops={resume_drops} after={}ms)",
                    resume_at.elapsed().as_millis()
                );
            }
            continue;
        }

        let started = Instant::now();
        jpeg.clear();
        match Encoder::new(&mut jpeg, JPEG_QUALITY).encode(
            &rgb,
            FRAME_WIDTH as u16,
            FRAME_HEIGHT as u16,
            ColorType::Rgb,
        ) {
            Ok(()) => {
                seq = seq.wrapping_add(1);
                let encoded_len = jpeg.len();
                let frame = Arc::new(core::mem::take(&mut jpeg));
                let previous = publish(seq, frame);
                jpeg = match previous {
                    Some(previous) => match Arc::try_unwrap(previous) {
                        // No reader holds the old frame: reuse its allocation.
                        Ok(mut buffer) => {
                            buffer.clear();
                            buffer
                        }
                        // A stream is still writing it; give this encode a
                        // fresh buffer rather than block the capture loop.
                        Err(shared) => {
                            drop(shared);
                            alloc::vec::Vec::with_capacity(64 * 1024)
                        }
                    },
                    None => alloc::vec::Vec::with_capacity(64 * 1024),
                };
                hud::set_camera(true);
                if first_after_resume || seq == 1 || seq.is_multiple_of(30) {
                    println!(
                        "camera: seq={seq} jpeg={encoded_len}B encode={}us resume={}ms drops={resume_drops}",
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

fn make_stream() -> Result<DmaRxStreamBuf, ()> {
    static DESCRIPTORS: StaticCell<BounceDescriptors> = StaticCell::new();
    static BUFFER: StaticCell<BounceBuffer> = StaticCell::new();

    let descriptors = DESCRIPTORS.init(BounceDescriptors(
        [const { DmaDescriptor::EMPTY }; BOUNCE_DESCRIPTORS],
    ));
    let buffer = BUFFER.init(BounceBuffer([0; BOUNCE_BYTES]));

    // SAFETY: both live in static storage, are 64-byte aligned, and stay
    // alive for the firmware's lifetime, so the DMA engine sees stable
    // addresses. The buffer is exactly descriptors × line size, so
    // `DmaRxStreamBuf` gives every descriptor one line.
    let descriptors = unsafe { DmaAlignedMut::new_unchecked(&mut descriptors.0[..]) };
    let buffer = unsafe { DmaAlignedMut::new_unchecked(&mut buffer.0[..]) };
    DmaRxStreamBuf::new(descriptors, buffer).map_err(|_| ())
}

fn rgb565_to_rgb888(source: &[u8], destination: &mut [u8]) {
    for (pixel, output) in source.chunks_exact(2).zip(destination.chunks_exact_mut(3)) {
        // The LCD_CAM byte order default emits RGB565 high byte first.
        let value = u16::from_be_bytes([pixel[0], pixel[1]]);
        let r = ((value >> 11) & 0x1F) as u8;
        let g = ((value >> 5) & 0x3F) as u8;
        let b = (value & 0x1F) as u8;
        output[0] = (r << 3) | (r >> 2);
        output[1] = (g << 2) | (g >> 4);
        output[2] = (b << 3) | (b >> 2);
    }
}
