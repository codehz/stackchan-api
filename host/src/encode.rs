//! JPEG → I420 → VP8 and PCM16 → Opus.

use anyhow::{anyhow, Context, Result};
use image::RgbImage;
use opus::{Application, Channels, Decoder, Encoder as OpusEncoder};
use stackchan_proto::PCM_BYTES;

pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 240;

#[repr(C)]
struct VpxEnc {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn stackchan_vpx_new(w: u32, h: u32, bitrate_kbps: u32) -> *mut VpxEnc;
    fn stackchan_vpx_encode(
        enc: *mut VpxEnc,
        pts: i64,
        i420: *const u8,
        out: *mut u8,
        out_cap: i32,
    ) -> i32;
    fn stackchan_vpx_free(enc: *mut VpxEnc);
}

pub struct VideoEncoder {
    raw: *mut VpxEnc,
    pts: i64,
    i420: Vec<u8>,
    packet: Vec<u8>,
}

unsafe impl Send for VideoEncoder {}

impl VideoEncoder {
    pub fn new() -> Result<Self> {
        let raw = unsafe { stackchan_vpx_new(WIDTH, HEIGHT, 250) };
        if raw.is_null() {
            return Err(anyhow!("vp8 init failed"));
        }
        Ok(Self {
            raw,
            pts: 0,
            i420: vec![0; (WIDTH * HEIGHT * 3 / 2) as usize],
            packet: vec![0; 64 * 1024],
        })
    }

    pub fn encode_jpeg(&mut self, jpeg: &[u8]) -> Result<Option<Vec<u8>>> {
        let image = image::load_from_memory(jpeg).context("jpeg decode")?.to_rgb8();
        if image.width() != WIDTH || image.height() != HEIGHT {
            return Ok(None);
        }
        rgb_to_i420(&image, &mut self.i420);
        let n = unsafe {
            stackchan_vpx_encode(
                self.raw,
                self.pts,
                self.i420.as_ptr(),
                self.packet.as_mut_ptr(),
                self.packet.len() as i32,
            )
        };
        if n < 0 {
            return Err(anyhow!("vp8 encode failed"));
        }
        self.pts += 100;
        if n == 0 {
            Ok(None)
        } else {
            Ok(Some(self.packet[..n as usize].to_vec()))
        }
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        unsafe { stackchan_vpx_free(self.raw) };
    }
}

pub fn opus_encoder() -> Result<OpusEncoder> {
    OpusEncoder::new(16_000, Channels::Mono, Application::Voip).context("opus encoder")
}

pub fn opus_decoder() -> Result<Decoder> {
    Decoder::new(16_000, Channels::Mono).context("opus decoder")
}

pub fn encode_pcm(encoder: &mut OpusEncoder, pcm: &[u8; PCM_BYTES]) -> Result<Vec<u8>> {
    let mut samples = [0i16; PCM_BYTES / 2];
    for (index, chunk) in pcm.chunks_exact(2).enumerate() {
        samples[index] = i16::from_le_bytes([chunk[0], chunk[1]]);
    }
    let mut packet = [0u8; 400];
    let n = encoder.encode(&samples, &mut packet).context("opus encode")?;
    Ok(packet[..n].to_vec())
}

pub fn decode_opus(decoder: &mut Decoder, packet: &[u8]) -> Result<Option<[u8; PCM_BYTES]>> {
    let mut samples = [0i16; 960];
    let n = decoder
        .decode(packet, &mut samples, false)
        .context("opus decode")?;
    if n != PCM_BYTES / 2 {
        return Ok(None);
    }
    let mut pcm = [0u8; PCM_BYTES];
    for (index, sample) in samples[..n].iter().enumerate() {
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
            y_plane[row * width + col] =
                ((66 * r + 129 * g + 25 * b + 128) >> 8).saturating_add(16).clamp(0, 255) as u8;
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
