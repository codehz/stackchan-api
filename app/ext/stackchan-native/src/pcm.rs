//! 16 kHz hop PCM: cpal on Linux and Android (Oboe), stub elsewhere. NSH
//! `Sound` is not a 20 ms ring.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use stackchan_proto::PCM_BYTES;

pub const SAMPLE_RATE: u32 = 16_000;
pub const FRAME_SAMPLES: usize = PCM_BYTES / 2;
/// Four 20 ms frames: do not queue more hop PCM than this.
pub const MAX_PLAY_FRAMES: usize = 4;
pub const MAX_PLAY_SAMPLES: usize = FRAME_SAMPLES * MAX_PLAY_FRAMES;

/// Asks for `RECORD_AUDIO` when PTT starts. No-op off Android.
pub(crate) fn ensure_microphone() {
    #[cfg(target_os = "android")]
    crate::android_audio::ensure_microphone();
}

/// Diagnostics go to the platform log on Android (`logcat`), stderr elsewhere.
fn warn(message: std::fmt::Arguments<'_>) {
    #[cfg(target_os = "android")]
    log::warn!("{message}");
    #[cfg(not(target_os = "android"))]
    eprintln!("{message}");
}

/// Local play/capture. cpal `Stream` is not `Send` on ALSA, so it lives on
/// one worker thread; hop I/O stays on tokio.
pub struct PcmEngine {
    play: Arc<Mutex<VecDeque<i16>>>,
    capturing: Arc<AtomicBool>,
    cmd: std::sync::mpsc::Sender<PcmCmd>,
}

enum PcmCmd {
    Sync {
        listen: bool,
        ptt: bool,
        device: Option<stackchan_link::Device>,
    },
    Stop,
}

impl PcmEngine {
    pub fn new() -> Self {
        let play = Arc::new(Mutex::new(VecDeque::new()));
        let capturing = Arc::new(AtomicBool::new(false));
        let (cmd, rx) = std::sync::mpsc::channel();
        let thread_play = Arc::clone(&play);
        let thread_capturing = Arc::clone(&capturing);
        let _ = std::thread::Builder::new()
            .name("stackchan-pcm".into())
            .spawn(move || pcm_thread(rx, thread_play, thread_capturing));
        Self {
            play,
            capturing,
            cmd,
        }
    }

    pub fn push_uplink(&self, pcm: &[u8; PCM_BYTES]) {
        let mut q = self.play.lock().expect("pcm play");
        push_play_frame(&mut q, pcm);
    }

    pub fn sync(&self, device: Option<&stackchan_link::Device>, listen: bool, ptt: bool) {
        self.capturing.store(ptt, Ordering::Release);
        if !listen {
            self.play.lock().expect("pcm play").clear();
        }
        let _ = self.cmd.send(PcmCmd::Sync {
            listen,
            ptt,
            device: device.cloned(),
        });
    }

    pub fn stop_all(&self) {
        self.capturing.store(false, Ordering::Release);
        self.play.lock().expect("pcm play").clear();
        let _ = self.cmd.send(PcmCmd::Stop);
    }
}

fn pcm_thread(
    rx: std::sync::mpsc::Receiver<PcmCmd>,
    play: Arc<Mutex<VecDeque<i16>>>,
    capturing: Arc<AtomicBool>,
) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let mut output = None;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let mut input = None;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let mut last_output_error: Option<String> = None;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let mut last_input_error: Option<String> = None;
    while let Ok(cmd) = rx.recv() {
        match cmd {
            PcmCmd::Sync {
                listen,
                ptt,
                device,
            } => {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                {
                    if listen {
                        if output.is_none() {
                            match start_output(Arc::clone(&play)) {
                                Ok(stream) => {
                                    output = Some(stream);
                                    last_output_error = None;
                                    #[cfg(target_os = "android")]
                                    log::info!("pcm: output stream started");
                                }
                                Err(error) => {
                                    if last_output_error.as_deref() != Some(error.as_str()) {
                                        warn(format_args!("pcm: output: {error}"));
                                        last_output_error = Some(error);
                                    }
                                }
                            }
                        }
                    } else {
                        output = None;
                        last_output_error = None;
                    }
                    if ptt {
                        if input.is_none() {
                            if let Some(device) = device {
                                match start_input(device, Arc::clone(&capturing)) {
                                    Ok(stream) => {
                                        input = Some(stream);
                                        last_input_error = None;
                                        #[cfg(target_os = "android")]
                                        log::info!("pcm: input stream started");
                                    }
                                    Err(error) => {
                                        if last_input_error.as_deref() != Some(error.as_str()) {
                                            warn(format_args!("pcm: input: {error}"));
                                            last_input_error = Some(error);
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        input = None;
                        last_input_error = None;
                    }
                }
                #[cfg(not(any(target_os = "linux", target_os = "android")))]
                {
                    let _ = (listen, ptt, device, &play, &capturing);
                }
            }
            PcmCmd::Stop => {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                {
                    output = None;
                    input = None;
                }
            }
        }
    }
}

pub fn push_play_frame(q: &mut VecDeque<i16>, pcm: &[u8; PCM_BYTES]) {
    for chunk in pcm.chunks_exact(2) {
        q.push_back(i16::from_le_bytes([chunk[0], chunk[1]]));
    }
    while q.len() > MAX_PLAY_SAMPLES {
        q.pop_front();
    }
}

pub fn pull_play_sample(q: &mut VecDeque<i16>, up: &mut PlayHold) -> i16 {
    if up.dst_hz == 0 || up.dst_hz == SAMPLE_RATE {
        return q.pop_front().unwrap_or(0);
    }
    if !up.primed {
        up.current = q.pop_front().unwrap_or(0);
        up.primed = true;
    }
    up.acc += SAMPLE_RATE as f64 / f64::from(up.dst_hz);
    while up.acc >= 1.0 {
        if let Some(sample) = q.pop_front() {
            up.current = sample;
        }
        up.acc -= 1.0;
    }
    up.current
}

#[derive(Debug)]
pub struct PlayHold {
    pub dst_hz: u32,
    pub acc: f64,
    pub current: i16,
    primed: bool,
}

impl PlayHold {
    pub fn new(dst_hz: u32) -> Self {
        Self {
            dst_hz,
            acc: 0.0,
            current: 0,
            primed: false,
        }
    }
}

#[derive(Debug)]
pub struct CaptureResampler {
    src_hz: u32,
    pos: f64,
    buf: Vec<i16>,
}

impl CaptureResampler {
    pub fn new(src_hz: u32) -> Self {
        Self {
            src_hz: src_hz.max(1),
            pos: 0.0,
            buf: Vec::new(),
        }
    }

    pub fn push_mono(&mut self, samples: &[i16], out: &mut Vec<i16>) {
        if samples.is_empty() {
            return;
        }
        self.buf.extend_from_slice(samples);
        let step = f64::from(self.src_hz) / f64::from(SAMPLE_RATE);
        while (self.pos + 1.0) < self.buf.len() as f64 {
            let index = self.pos.floor() as usize;
            let frac = self.pos - index as f64;
            let a = f64::from(self.buf[index]);
            let b = f64::from(self.buf[index + 1]);
            out.push((a + (b - a) * frac) as i16);
            self.pos += step;
        }
        let keep = self.pos.floor() as usize;
        if keep > 0 {
            self.buf.drain(..keep.min(self.buf.len()));
            self.pos -= keep as f64;
            if self.pos < 0.0 {
                self.pos = 0.0;
            }
        }
    }
}

pub fn downmix_i16(frame: &[i16], channels: usize) -> i16 {
    if channels == 0 || frame.is_empty() {
        return 0;
    }
    let n = channels.min(frame.len());
    if n == 1 {
        return frame[0];
    }
    let sum: i32 = frame.iter().take(n).map(|s| i32::from(*s)).sum();
    (sum / n as i32) as i16
}

pub fn pack_frame(samples: &[i16]) -> [u8; PCM_BYTES] {
    let mut pcm = [0u8; PCM_BYTES];
    for (index, sample) in samples.iter().take(FRAME_SAMPLES).enumerate() {
        let bytes = sample.to_le_bytes();
        pcm[index * 2] = bytes[0];
        pcm[index * 2 + 1] = bytes[1];
    }
    pcm
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn start_output(play: Arc<Mutex<VecDeque<i16>>>) -> Result<cpal::Stream, String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "no output device".to_owned())?;
    let config = device
        .default_output_config()
        .map_err(|error| error.to_string())?;
    let sample_rate = config.sample_rate().0;
    let channels = config.channels() as usize;
    let format = config.sample_format();
    let stream_config = config.config();
    let err = |error| warn(format_args!("pcm: output callback: {error}"));

    let stream = match format {
        cpal::SampleFormat::F32 => {
            let mut up = PlayHold::new(sample_rate);
            device
                .build_output_stream(
                    &stream_config,
                    move |data: &mut [f32], _| {
                        fill_output(data, channels, &play, &mut up, |s| s as f32 / 32768.0);
                    },
                    err,
                    None,
                )
                .map_err(|error| error.to_string())?
        }
        cpal::SampleFormat::I16 => {
            let mut up = PlayHold::new(sample_rate);
            device
                .build_output_stream(
                    &stream_config,
                    move |data: &mut [i16], _| {
                        fill_output(data, channels, &play, &mut up, |s| s);
                    },
                    err,
                    None,
                )
                .map_err(|error| error.to_string())?
        }
        other => return Err(format!("unsupported output format {other}")),
    };
    stream.play().map_err(|error| error.to_string())?;
    Ok(stream)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn fill_output<T: Copy>(
    data: &mut [T],
    channels: usize,
    play: &Mutex<VecDeque<i16>>,
    up: &mut PlayHold,
    map: impl Fn(i16) -> T,
) {
    let mut q = play.lock().expect("pcm play");
    let ch = channels.max(1);
    for frame in data.chunks_mut(ch) {
        let sample = map(pull_play_sample(&mut q, up));
        for slot in frame {
            *slot = sample;
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn start_input(
    hop: stackchan_link::Device,
    capturing: Arc<AtomicBool>,
) -> Result<cpal::Stream, String> {
    #[cfg(target_os = "android")]
    if !crate::android_audio::granted() {
        return Err("microphone permission not granted".to_owned());
    }
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| "no input device".to_owned())?;
    let config = device
        .default_input_config()
        .map_err(|error| error.to_string())?;
    let sample_rate = config.sample_rate().0;
    let channels = config.channels() as usize;
    let format = config.sample_format();
    let stream_config = config.config();
    let err = |error| warn(format_args!("pcm: input callback: {error}"));

    let stream = match format {
        cpal::SampleFormat::F32 => {
            let mut resample = CaptureResampler::new(sample_rate);
            let mut pending = Vec::new();
            let mut mono = Vec::new();
            device
                .build_input_stream(
                    &stream_config,
                    move |data: &[f32], _| {
                        if !capturing.load(Ordering::Relaxed) {
                            return;
                        }
                        ingest_f32(data, channels, &mut resample, &mut pending, &mut mono, &hop);
                    },
                    err,
                    None,
                )
                .map_err(|error| error.to_string())?
        }
        cpal::SampleFormat::I16 => {
            let mut resample = CaptureResampler::new(sample_rate);
            let mut pending = Vec::new();
            let mut mono = Vec::new();
            device
                .build_input_stream(
                    &stream_config,
                    move |data: &[i16], _| {
                        if !capturing.load(Ordering::Relaxed) {
                            return;
                        }
                        ingest_i16(data, channels, &mut resample, &mut pending, &mut mono, &hop);
                    },
                    err,
                    None,
                )
                .map_err(|error| error.to_string())?
        }
        other => return Err(format!("unsupported input format {other}")),
    };
    stream.play().map_err(|error| error.to_string())?;
    Ok(stream)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn ingest_f32(
    data: &[f32],
    channels: usize,
    resample: &mut CaptureResampler,
    pending: &mut Vec<i16>,
    mono: &mut Vec<i16>,
    hop: &stackchan_link::Device,
) {
    let ch = channels.max(1);
    mono.clear();
    for frame in data.chunks(ch) {
        let mut sum = 0.0;
        for sample in frame {
            sum += *sample;
        }
        let avg = (sum / ch as f32).clamp(-1.0, 1.0);
        mono.push((avg * 32767.0) as i16);
    }
    drain_capture(resample, mono, pending, hop);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn ingest_i16(
    data: &[i16],
    channels: usize,
    resample: &mut CaptureResampler,
    pending: &mut Vec<i16>,
    mono: &mut Vec<i16>,
    hop: &stackchan_link::Device,
) {
    let ch = channels.max(1);
    mono.clear();
    for frame in data.chunks(ch) {
        mono.push(downmix_i16(frame, ch));
    }
    drain_capture(resample, mono, pending, hop);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn drain_capture(
    resample: &mut CaptureResampler,
    mono: &[i16],
    pending: &mut Vec<i16>,
    hop: &stackchan_link::Device,
) {
    let mut out = Vec::new();
    resample.push_mono(mono, &mut out);
    pending.extend_from_slice(&out);
    while pending.len() >= FRAME_SAMPLES {
        let frame = pack_frame(&pending[..FRAME_SAMPLES]);
        pending.drain(..FRAME_SAMPLES);
        hop.try_send_pcm_down(frame);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_queue_drops_past_80ms() {
        let mut q = VecDeque::new();
        let frame = [0u8; PCM_BYTES];
        for _ in 0..6 {
            push_play_frame(&mut q, &frame);
        }
        assert_eq!(q.len(), MAX_PLAY_SAMPLES);
    }

    #[test]
    fn pack_roundtrip_silence() {
        let pcm = pack_frame(&[0; FRAME_SAMPLES]);
        assert_eq!(pcm.len(), PCM_BYTES);
        assert!(pcm.iter().all(|b| *b == 0));
    }

    #[test]
    fn downsample_48k_to_16k() {
        let mut resample = CaptureResampler::new(48_000);
        let mut out = Vec::new();
        let src: Vec<i16> = (0..48).map(|i| i * 100).collect();
        resample.push_mono(&src, &mut out);
        assert!(out.len() >= 14 && out.len() <= 16, "got {}", out.len());
    }

    #[test]
    fn hold_upsample_keeps_sample() {
        let mut q = VecDeque::from([1234i16]);
        let mut up = PlayHold::new(48_000);
        let first = pull_play_sample(&mut q, &mut up);
        assert_eq!(first, 1234);
        let second = pull_play_sample(&mut q, &mut up);
        assert_eq!(second, 1234);
    }

    #[test]
    fn downmix_stereo_averages() {
        assert_eq!(downmix_i16(&[100, 200], 2), 150);
    }
}
