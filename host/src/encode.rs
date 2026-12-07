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
    let mut packet = [0u8; MAX_PACKET_BYTES];
    let n = encoder
        .encode_s16(&samples, PCM_BYTES / 2, &mut packet)
        .context("opus encode")?;
    Ok(packet[..n].to_vec())
}

pub fn decode_opus(decoder: &mut OpusDecoder, packet: &[u8]) -> Result<Option<[u8; PCM_BYTES]>> {
    let mut samples = [0i16; PCM_BYTES / 2];
    let n = decoder
        .decode_s16(packet, PCM_BYTES / 2, &mut samples)
        .context("opus decode")?;
    if n != PCM_BYTES / 2 {
        return Ok(None);
    }
    let mut pcm = [0u8; PCM_BYTES];
    for (index, sample) in samples.iter().enumerate() {
        let bytes = sample.to_le_bytes();
        pcm[index * 2] = bytes[0];
        pcm[index * 2 + 1] = bytes[1];
    }
    Ok(Some(pcm))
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
