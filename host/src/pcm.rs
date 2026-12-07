//! Hop PCM dump: WAV wrap, hop stats, Opus round-trip.
//!
//! Isolates device capture from the encoder. 16 kHz mono PCM16 LE, 20 ms frames.

use anyhow::{Context, Result};
use opus_pure::Application;
use stackchan_proto::PCM_BYTES;

use crate::encode;

pub const SAMPLE_RATE: u32 = 16_000;
pub const FRAME_SAMPLES: usize = PCM_BYTES / 2;

pub fn frame_from_i16(samples: &[i16]) -> [u8; PCM_BYTES] {
    let mut pcm = [0u8; PCM_BYTES];
    for (index, sample) in samples.iter().take(FRAME_SAMPLES).enumerate() {
        let bytes = sample.to_le_bytes();
        pcm[index * 2] = bytes[0];
        pcm[index * 2 + 1] = bytes[1];
    }
    pcm
}

/// `phase_cycles` is oscillator phase in [0, 1).
pub fn fill_sine(out: &mut [i16], phase_cycles: &mut f64, hz: f64, amplitude: f64) {
    let step = hz / SAMPLE_RATE as f64;
    let amp = amplitude.clamp(0.0, 1.0) * 32_767.0;
    for sample in out {
        *sample = (amp * (*phase_cycles * std::f64::consts::TAU).sin()) as i16;
        *phase_cycles += step;
        *phase_cycles -= phase_cycles.floor();
    }
}

pub fn fill_chirp(
    out: &mut [i16],
    phase_cycles: &mut f64,
    t_sec: &mut f64,
    start_hz: f64,
    end_hz: f64,
    duration: f64,
    amplitude: f64,
) {
    let amp = amplitude.clamp(0.0, 1.0) * 32_767.0;
    let dt = 1.0 / SAMPLE_RATE as f64;
    let duration = duration.max(dt);
    for sample in out {
        let frac = (*t_sec / duration).clamp(0.0, 1.0);
        let hz = start_hz + (end_hz - start_hz) * frac;
        *sample = (amp * (*phase_cycles * std::f64::consts::TAU).sin()) as i16;
        *phase_cycles += hz * dt;
        *phase_cycles -= phase_cycles.floor();
        *t_sec += dt;
    }
}

pub fn fill_click(
    out: &mut [i16],
    sample_index: &mut u32,
    period_samples: u32,
    pulse_samples: u32,
    amplitude: f64,
) {
    let amp = (amplitude.clamp(0.0, 1.0) * 32_767.0) as i16;
    let period = period_samples.max(1);
    let pulse = pulse_samples.max(1).min(period);
    for sample in out {
        let pos = *sample_index % period;
        *sample = if pos < pulse { amp } else { 0 };
        *sample_index = sample_index.wrapping_add(1);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PcmStats {
    pub samples: usize,
    pub duration_ms: u32,
    pub dc: f64,
    pub rms: f64,
    pub peak: i16,
    pub rms_dbfs: f64,
    pub peak_dbfs: f64,
    pub crest: f64,
    pub clip_frac: f64,
    pub zcr: f64,
    pub mean_abs_diff: f64,
    pub highpass_ratio: f64,
    pub bit_ones: [f64; 16],
    pub band_db: [f64; 4],
    pub even_rms_dbfs: f64,
    pub odd_rms_dbfs: f64,
    pub swapped_rms_dbfs: f64,
    pub frame_head_peak: i16,
    pub frame_body_peak: i16,
    pub verdict: &'static str,
}

pub fn samples_from_le(bytes: &[u8]) -> Vec<i16> {
    bytes
        .chunks_exact(2)
        .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]))
        .collect()
}

pub fn write_wav(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

pub fn analyze(samples: &[i16]) -> PcmStats {
    let n = samples.len();
    if n == 0 {
        return PcmStats {
            samples: 0,
            duration_ms: 0,
            dc: 0.0,
            rms: 0.0,
            peak: 0,
            rms_dbfs: f64::NEG_INFINITY,
            peak_dbfs: f64::NEG_INFINITY,
            crest: 0.0,
            clip_frac: 0.0,
            zcr: 0.0,
            mean_abs_diff: 0.0,
            highpass_ratio: 0.0,
            bit_ones: [0.0; 16],
            band_db: [f64::NEG_INFINITY; 4],
            even_rms_dbfs: f64::NEG_INFINITY,
            odd_rms_dbfs: f64::NEG_INFINITY,
            swapped_rms_dbfs: f64::NEG_INFINITY,
            frame_head_peak: 0,
            frame_body_peak: 0,
            verdict: "empty",
        };
    }

    let mut sum = 0.0;
    let mut sum_sq = 0.0;
    let mut peak = 0i16;
    let mut clips = 0usize;
    let mut zc = 0usize;
    let mut abs_diff = 0.0;
    let mut bit_ones = [0u32; 16];
    let mut prev = 0i16;
    for (index, &sample) in samples.iter().enumerate() {
        let x = sample as f64;
        sum += x;
        sum_sq += x * x;
        peak = peak.max(sample.abs());
        if sample.abs() >= 32_000 {
            clips += 1;
        }
        if index > 0 {
            abs_diff += (sample as i32 - prev as i32).abs() as f64;
            if (sample ^ prev) < 0 {
                zc += 1;
            }
        }
        let bits = sample as u16;
        for bit in 0..16 {
            bit_ones[bit] += u32::from((bits >> bit) & 1);
        }
        prev = sample;
    }
    let n_f = n as f64;
    let dc = sum / n_f;
    let rms = (sum_sq / n_f).sqrt();
    let mean_abs_diff = abs_diff / (n.saturating_sub(1).max(1) as f64);
    let highpass_ratio = if rms > 1.0 { mean_abs_diff / rms } else { 0.0 };
    let mut ones = [0.0; 16];
    for bit in 0..16 {
        ones[bit] = bit_ones[bit] as f64 / n_f;
    }

    let even: Vec<i16> = samples.iter().copied().step_by(2).collect();
    let odd: Vec<i16> = samples.iter().copied().skip(1).step_by(2).collect();
    let swapped: Vec<i16> = samples
        .iter()
        .map(|s| i16::from_be_bytes(s.to_le_bytes()))
        .collect();
    let frame = PCM_BYTES / 2;
    let mut frame_head_peak = 0i16;
    let mut frame_body_peak = 0i16;
    for (index, &sample) in samples.iter().enumerate() {
        let a = sample.abs();
        if index % frame == 0 {
            frame_head_peak = frame_head_peak.max(a);
        } else {
            frame_body_peak = frame_body_peak.max(a);
        }
    }

    let stats = PcmStats {
        samples: n,
        duration_ms: (n as u64 * 1000 / SAMPLE_RATE as u64) as u32,
        dc,
        rms,
        peak,
        rms_dbfs: dbfs(rms),
        peak_dbfs: dbfs(peak as f64),
        crest: if rms > 1.0 { peak as f64 / rms } else { 0.0 },
        clip_frac: clips as f64 / n_f,
        zcr: zc as f64 / n_f,
        mean_abs_diff,
        highpass_ratio,
        bit_ones: ones,
        band_db: band_db(samples),
        even_rms_dbfs: rms_db(&even),
        odd_rms_dbfs: rms_db(&odd),
        swapped_rms_dbfs: rms_db(&swapped),
        frame_head_peak,
        frame_body_peak,
        verdict: "",
    };
    PcmStats {
        verdict: verdict(&stats),
        ..stats
    }
}

pub fn stats_json(stats: &PcmStats) -> serde_json::Value {
    serde_json::json!({
        "samples": stats.samples,
        "duration_ms": stats.duration_ms,
        "dc": round(stats.dc, 1),
        "rms": round(stats.rms, 1),
        "peak": stats.peak,
        "rms_dbfs": round(stats.rms_dbfs, 2),
        "peak_dbfs": round(stats.peak_dbfs, 2),
        "crest": round(stats.crest, 2),
        "clip_frac": round(stats.clip_frac, 4),
        "zcr": round(stats.zcr, 4),
        "mean_abs_diff": round(stats.mean_abs_diff, 1),
        "highpass_ratio": round(stats.highpass_ratio, 3),
        "bit_ones": stats.bit_ones.iter().map(|v| round(*v, 3)).collect::<Vec<_>>(),
        "band_db": {
            "0_250": round(stats.band_db[0], 1),
            "250_2000": round(stats.band_db[1], 1),
            "2000_4000": round(stats.band_db[2], 1),
            "4000_8000": round(stats.band_db[3], 1),
        },
        "even_rms_dbfs": round(stats.even_rms_dbfs, 2),
        "odd_rms_dbfs": round(stats.odd_rms_dbfs, 2),
        "swapped_rms_dbfs": round(stats.swapped_rms_dbfs, 2),
        "frame_head_peak": stats.frame_head_peak,
        "frame_body_peak": stats.frame_body_peak,
        "verdict": stats.verdict,
    })
}

pub fn opus_roundtrip(samples: &[i16], application: Application) -> Result<Vec<i16>> {
    let mut encoder =
        opus_pure::OpusEncoder::new(SAMPLE_RATE as i32, 1, application).context("opus encoder")?;
    let mut decoder = encode::opus_decoder()?;
    let frame = PCM_BYTES / 2;
    let mut out = Vec::with_capacity(samples.len());
    let mut packet = [0u8; opus_pure::MAX_PACKET_BYTES];
    for chunk in samples.chunks_exact(frame) {
        let n = encoder
            .encode_s16(chunk, frame, &mut packet)
            .context("opus encode")?;
        let decoded = encode::decode_opus(&mut decoder, &packet[..n])?;
        out.extend_from_slice(&decoded);
    }
    Ok(out)
}

pub fn residual_rms(original: &[i16], roundtrip: &[i16]) -> f64 {
    let n = original.len().min(roundtrip.len());
    if n == 0 {
        return 0.0;
    }
    let sum_sq: f64 = original
        .iter()
        .zip(roundtrip)
        .take(n)
        .map(|(a, b)| {
            let d = *a as f64 - *b as f64;
            d * d
        })
        .sum();
    (sum_sq / n as f64).sqrt()
}

fn dbfs(amp: f64) -> f64 {
    if amp <= 0.0 {
        f64::NEG_INFINITY
    } else {
        20.0 * (amp / 32768.0).log10()
    }
}

fn rms_db(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return f64::NEG_INFINITY;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|s| {
            let x = *s as f64;
            x * x
        })
        .sum();
    dbfs((sum_sq / samples.len() as f64).sqrt())
}

fn band_db(samples: &[i16]) -> [f64; 4] {
    const N: usize = 256;
    if samples.len() < N {
        return [f64::NEG_INFINITY; 4];
    }
    let start = (samples.len() - N) / 2;
    let window: Vec<f64> = samples[start..start + N]
        .iter()
        .map(|s| *s as f64)
        .collect();
    // bin k = k * 16000 / 256 = k * 62.5 Hz
    let energy = |lo: usize, hi: usize| -> f64 {
        let mut e = 0.0;
        for k in lo..hi {
            e += goertzel(&window, k);
        }
        e / (hi - lo).max(1) as f64
    };
    [
        dbfs(energy(1, 5).sqrt() / N as f64),    // 62–250 Hz
        dbfs(energy(5, 32).sqrt() / N as f64),   // 250–2000
        dbfs(energy(32, 64).sqrt() / N as f64),  // 2–4 kHz
        dbfs(energy(64, 128).sqrt() / N as f64), // 4–8 kHz
    ]
}

fn goertzel(x: &[f64], k: usize) -> f64 {
    let n = x.len();
    let w = std::f64::consts::TAU * (k as f64) / (n as f64);
    let coeff = 2.0 * w.cos();
    let mut s1 = 0.0;
    let mut s2 = 0.0;
    for &sample in x {
        let s0 = sample + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    s1 * s1 + s2 * s2 - coeff * s1 * s2
}

fn verdict(stats: &PcmStats) -> &'static str {
    let bit_entropy_hi = (8..15)
        .map(|b| {
            let p = stats.bit_ones[b];
            (p - 0.5).abs()
        })
        .sum::<f64>()
        / 7.0;
    if stats.frame_head_peak >= 4000
        && stats.frame_head_peak as i32 > 4 * (stats.frame_body_peak as i32).max(1)
    {
        "dma_frame_glitch"
    } else if stats.clip_frac > 0.05 {
        "clipping"
    } else if stats.rms_dbfs > -12.0 && stats.crest < 2.2 && stats.highpass_ratio > 0.8 {
        "digital_hash"
    } else if bit_entropy_hi < 0.08 && stats.highpass_ratio > 0.9 && stats.rms_dbfs > -20.0 {
        "digital_hash"
    } else if stats.rms_dbfs < -45.0 {
        "too_quiet"
    } else if (stats.even_rms_dbfs - stats.odd_rms_dbfs).abs() > 12.0 {
        "channel_imbalance"
    } else if stats.swapped_rms_dbfs + 12.0 < stats.rms_dbfs {
        "maybe_endian"
    } else if stats.band_db[3] > stats.band_db[1] + 6.0 {
        "high_band_noise"
    } else {
        "analog_ok"
    }
}

fn round(value: f64, digits: i32) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let f = 10f64.powi(digits);
    (value * f).round() / f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_is_44_plus_payload() {
        let wav = write_wav(&[1, -2, 3]);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + 6);
        assert_eq!(&wav[44..], &[1, 0, 0xfe, 0xff, 3, 0]);
    }

    #[test]
    fn silence_is_too_quiet() {
        let stats = analyze(&[0i16; 320]);
        assert_eq!(stats.verdict, "too_quiet");
        assert!(stats.rms < 1.0);
    }

    #[test]
    fn full_scale_square_clips() {
        let mut samples = vec![32767i16; 160];
        samples.extend(std::iter::repeat(-32767).take(160));
        let stats = analyze(&samples);
        assert_eq!(stats.verdict, "clipping");
        assert!(stats.clip_frac > 0.9);
    }

    #[test]
    fn lfsr_noise_is_digital_hash() {
        let mut x: u16 = 0xACE1;
        let samples: Vec<i16> = (0..2048)
            .map(|_| {
                x ^= x << 7;
                x ^= x >> 9;
                x ^= x << 8;
                x as i16
            })
            .collect();
        let stats = analyze(&samples);
        assert_eq!(stats.verdict, "digital_hash", "{stats:?}");
    }

    #[test]
    fn dma_start_click_is_frame_glitch() {
        let mut samples = vec![80i16; 640];
        samples[0] = 20_000;
        samples[320] = -18_000;
        let stats = analyze(&samples);
        assert_eq!(stats.verdict, "dma_frame_glitch");
        assert_eq!(stats.frame_head_peak, 20_000);
        assert_eq!(stats.frame_body_peak, 80);
    }

    #[test]
    fn sine_1k_has_expected_zero_crossings() {
        let mut samples = [0i16; FRAME_SAMPLES];
        let mut phase = 0.0;
        fill_sine(&mut samples, &mut phase, 1000.0, 0.5);
        let zc = samples.windows(2).filter(|w| (w[0] ^ w[1]) < 0).count();
        // 20 ms of 1 kHz ≈ 20 cycles → ~40 zero crossings.
        assert!((36..=44).contains(&zc), "zc={zc}");
        assert!(samples.iter().copied().map(i16::abs).max().unwrap() > 10_000);
    }
}
