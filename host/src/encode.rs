//! JPEG → I420 → VP8 and PCM16 → Opus.

use anyhow::{Context, Result};
use image::RgbImage;
use opus_pure::{Application, OpusDecoder, OpusEncoder, MAX_PACKET_BYTES};
use oxideav_vp8::{
    encode_keyframe_with_options, EncodeEffort, I420Frame, KeyframeEncodeOptions, KeyframeParams,
};
use stackchan_proto::PCM_BYTES;

pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 240;

pub struct VideoEncoder {
    i420: Vec<u8>,
    params: KeyframeParams,
    options: KeyframeEncodeOptions,
}

impl VideoEncoder {
    pub fn new() -> Self {
        Self {
            i420: vec![0; (WIDTH * HEIGHT * 3 / 2) as usize],
            params: KeyframeParams::default(),
            options: KeyframeEncodeOptions::new().with_effort(EncodeEffort::Fast),
        }
    }

    pub fn encode_jpeg(&mut self, jpeg: &[u8]) -> Result<Option<Vec<u8>>> {
        let image = image::load_from_memory(jpeg)
            .context("jpeg decode")?
            .to_rgb8();
        if image.width() != WIDTH || image.height() != HEIGHT {
            return Ok(None);
        }
        rgb_to_i420(&image, &mut self.i420);
        let y_size = (WIDTH * HEIGHT) as usize;
        let uv_size = y_size / 4;
        let (y, rest) = self.i420.split_at(y_size);
        let (u, v) = rest.split_at(uv_size);
        let frame = I420Frame::packed(WIDTH, HEIGHT, y, u, v);
        let packet = encode_keyframe_with_options(&frame, &self.params, &self.options)
            .map_err(|error| anyhow::anyhow!("vp8 encode failed: {error}"))?;
        if packet.is_empty() {
            Ok(None)
        } else {
            Ok(Some(packet))
        }
    }
}

pub fn opus_encoder() -> Result<OpusEncoder> {
    OpusEncoder::new(16_000, 1, Application::Voip).context("opus encoder")
}

pub fn opus_decoder() -> Result<OpusDecoder> {
    OpusDecoder::new(16_000, 1).context("opus decoder")
}

pub fn encode_pcm(encoder: &mut OpusEncoder, pcm: &[u8; PCM_BYTES]) -> Result<Vec<u8>> {
    let mut samples = [0i16; PCM_BYTES / 2];
    for (index, chunk) in pcm.chunks_exact(2).enumerate() {
        samples[index] = i16::from_le_bytes([chunk[0], chunk[1]]);
    }
    // One-shot I2S DMA leaves a full-scale click in sample 0 of most 20 ms frames.
    if samples.len() >= 2 {
        samples[0] = samples[1];
    }
    let mut packet = [0u8; MAX_PACKET_BYTES];
    let n = encoder
        .encode_s16(&samples, PCM_BYTES / 2, &mut packet)
        .context("opus encode")?;
    Ok(packet[..n].to_vec())
}

pub fn decode_opus(decoder: &mut OpusDecoder, packet: &[u8]) -> Result<Vec<i16>> {
    if packet.is_empty() {
        return Ok(Vec::new());
    }
    // Browser Opus is 2.5–60 ms. 60 ms at 16 kHz is 960 samples/ch.
    let mut samples = [0i16; 960];
    let n = decoder
        .decode_s16(packet, samples.len(), &mut samples)
        .context("opus decode")?;
    Ok(samples[..n].to_vec())
}

pub fn drain_pcm_frames(pending: &mut Vec<i16>, incoming: &[i16]) -> Vec<[u8; PCM_BYTES]> {
    pending.extend_from_slice(incoming);
    let mut frames = Vec::new();
    while pending.len() >= PCM_BYTES / 2 {
        let mut pcm = [0u8; PCM_BYTES];
        for (index, sample) in pending.drain(..PCM_BYTES / 2).enumerate() {
            let bytes = sample.to_le_bytes();
            pcm[index * 2] = bytes[0];
            pcm[index * 2 + 1] = bytes[1];
        }
        frames.push(pcm);
    }
    frames
}

fn rgb_to_i420(image: &RgbImage, out: &mut [u8]) {
    let width = image.width() as usize;
    let height = image.height() as usize;
    let y_size = width * height;
    let uv_size = y_size / 4;
    debug_assert_eq!(out.len(), y_size + uv_size * 2);
    let (y_plane, rest) = out.split_at_mut(y_size);
    let (u_plane, v_plane) = rest.split_at_mut(uv_size);
    let raw = image.as_raw();

    for row in 0..height {
        for col in 0..width {
            let index = (row * width + col) * 3;
            let r = raw[index] as i32;
            let g = raw[index + 1] as i32;
            let b = raw[index + 2] as i32;
            y_plane[row * width + col] = ((66 * r + 129 * g + 25 * b + 128) >> 8)
                .saturating_add(16)
                .clamp(0, 255) as u8;
            if row % 2 == 0 && col % 2 == 0 {
                let uv = (row / 2) * (width / 2) + col / 2;
                u_plane[uv] = ((-38 * r - 74 * g + 112 * b + 128) >> 8)
                    .saturating_add(128)
                    .clamp(0, 255) as u8;
                v_plane[uv] = ((112 * r - 94 * g - 18 * b + 128) >> 8)
                    .saturating_add(128)
                    .clamp(0, 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_pcm_frames_packs_10ms_pairs() {
        let mut pending = Vec::new();
        let ten_ms = vec![1i16; 160];
        assert!(drain_pcm_frames(&mut pending, &ten_ms).is_empty());
        let frames = drain_pcm_frames(&mut pending, &ten_ms);
        assert_eq!(frames.len(), 1);
        assert_eq!(pending.len(), 0);
        assert_eq!(&frames[0][..4], &[1, 0, 1, 0]);
    }

    #[test]
    fn browser_48k_stereo_20ms_decodes_to_16k_mono() {
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Voip).unwrap();
        let mut pcm = vec![0i16; 960 * 2];
        for i in 0..960 {
            let sample = ((i as i32 % 40) * 400 - 8000) as i16;
            pcm[i * 2] = sample;
            pcm[i * 2 + 1] = sample;
        }
        let mut packet = [0u8; MAX_PACKET_BYTES];
        let n = encoder.encode_s16(&pcm, 960, &mut packet).unwrap();
        let mut decoder = opus_decoder().unwrap();
        let samples = decode_opus(&mut decoder, &packet[..n]).unwrap();
        assert_eq!(samples.len(), 320);
        let peak = samples.iter().map(|s| s.abs()).max().unwrap();
        assert!(peak > 100, "decoded peak {peak} looks like silence");
    }

    #[test]
    fn browser_48k_stereo_10ms_needs_two_packets() {
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Voip).unwrap();
        let mut decoder = opus_decoder().unwrap();
        let mut pending = Vec::new();
        let mut packet = [0u8; MAX_PACKET_BYTES];
        let mut frames = Vec::new();
        for _ in 0..2 {
            let mut pcm = vec![0i16; 480 * 2];
            for i in 0..480 {
                let sample = ((i as i32 % 20) * 800 - 8000) as i16;
                pcm[i * 2] = sample;
                pcm[i * 2 + 1] = sample;
            }
            let n = encoder.encode_s16(&pcm, 480, &mut packet).unwrap();
            let samples = decode_opus(&mut decoder, &packet[..n]).unwrap();
            assert_eq!(samples.len(), 160);
            frames.extend(drain_pcm_frames(&mut pending, &samples));
        }
        assert_eq!(frames.len(), 1);
    }
}
