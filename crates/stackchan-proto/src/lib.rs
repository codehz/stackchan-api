//! Device-hop framing: `SCN1` UDP datagrams carry control JSON (kind 4) and media.
//!
//! One socket on [`CONTROL_PORT`] serves both. Control datagrams are single-fragment
//! JSON bodies bounded by [`CONTROL_MAX_JSON`]; nobody length-prefixes them.
//!
//! `no_std` by default. Enable `std` for the JPEG reassembler used by the relay.

#![no_std]

#[cfg(any(test, feature = "alloc"))]
extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

use serde::{Deserialize, Serialize};

pub const CONTROL_PORT: u16 = 3232;
pub const MEDIA_PORT: u16 = 3232;
pub const CONTROL_MAX_JSON: usize = 1024;
pub const UDP_HEADER_LEN: usize = 12;
pub const UDP_MAX_PAYLOAD: usize = 1200;
pub const UDP_MAX_PACKET: usize = UDP_HEADER_LEN + UDP_MAX_PAYLOAD;
pub const PCM_BYTES: usize = 640;
pub const JPEG_REASSEMBLY_MS: u64 = 100;
pub const MAGIC: [u8; 4] = *b"SCN1";

pub const DEFAULT_LOOK_SPEED: u16 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MediaKind {
    Jpeg = 1,
    PcmUp = 2,
    PcmDown = 3,
    Control = 4,
}

impl MediaKind {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Jpeg),
            2 => Some(Self::PcmUp),
            3 => Some(Self::PcmDown),
            4 => Some(Self::Control),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaHeader {
    pub kind: MediaKind,
    pub seq: u16,
    pub frag_idx: u16,
    pub frag_cnt: u16,
}

impl MediaHeader {
    pub fn write(self, out: &mut [u8]) -> Option<usize> {
        if out.len() < UDP_HEADER_LEN {
            return None;
        }
        out[..4].copy_from_slice(&MAGIC);
        out[4] = self.kind as u8;
        out[5] = 0;
        out[6..8].copy_from_slice(&self.seq.to_le_bytes());
        out[8..10].copy_from_slice(&self.frag_idx.to_le_bytes());
        out[10..12].copy_from_slice(&self.frag_cnt.to_le_bytes());
        Some(UDP_HEADER_LEN)
    }

    pub fn parse(packet: &[u8]) -> Option<(Self, &[u8])> {
        if packet.len() < UDP_HEADER_LEN {
            return None;
        }
        if packet[..4] != MAGIC || packet[5] != 0 {
            return None;
        }
        let kind = MediaKind::from_u8(packet[4])?;
        let seq = u16::from_le_bytes([packet[6], packet[7]]);
        let frag_idx = u16::from_le_bytes([packet[8], packet[9]]);
        let frag_cnt = u16::from_le_bytes([packet[10], packet[11]]);
        if frag_cnt == 0 || frag_idx >= frag_cnt {
            return None;
        }
        let payload = &packet[UDP_HEADER_LEN..];
        if payload.len() > UDP_MAX_PAYLOAD {
            return None;
        }
        match kind {
            MediaKind::PcmUp | MediaKind::PcmDown => {
                if frag_idx != 0 || frag_cnt != 1 || payload.len() != PCM_BYTES {
                    return None;
                }
            }
            MediaKind::Control => {
                if frag_idx != 0 || frag_cnt != 1 || payload.is_empty() {
                    return None;
                }
                if payload.len() > CONTROL_MAX_JSON {
                    return None;
                }
            }
            MediaKind::Jpeg => {}
        }
        Some((
            Self {
                kind,
                seq,
                frag_idx,
                frag_cnt,
            },
            payload,
        ))
    }
}

pub fn jpeg_frag_count(len: usize) -> u16 {
    if len == 0 {
        1
    } else {
        len.div_ceil(UDP_MAX_PAYLOAD) as u16
    }
}

/// Pack fragment `frag_idx` of `jpeg` into `out`. Returns the datagram length.
pub fn write_jpeg_fragment(seq: u16, jpeg: &[u8], frag_idx: u16, out: &mut [u8]) -> Option<usize> {
    let frag_cnt = jpeg_frag_count(jpeg.len());
    if frag_idx >= frag_cnt {
        return None;
    }
    let start = frag_idx as usize * UDP_MAX_PAYLOAD;
    let end = core::cmp::min(start + UDP_MAX_PAYLOAD, jpeg.len());
    let payload = &jpeg[start..end];
    if out.len() < UDP_HEADER_LEN + payload.len() {
        return None;
    }
    MediaHeader {
        kind: MediaKind::Jpeg,
        seq,
        frag_idx,
        frag_cnt,
    }
    .write(out)?;
    out[UDP_HEADER_LEN..UDP_HEADER_LEN + payload.len()].copy_from_slice(payload);
    Some(UDP_HEADER_LEN + payload.len())
}

pub fn write_pcm(
    kind: MediaKind,
    seq: u16,
    pcm: &[u8; PCM_BYTES],
    out: &mut [u8],
) -> Option<usize> {
    if !matches!(kind, MediaKind::PcmUp | MediaKind::PcmDown) {
        return None;
    }
    if out.len() < UDP_HEADER_LEN + PCM_BYTES {
        return None;
    }
    MediaHeader {
        kind,
        seq,
        frag_idx: 0,
        frag_cnt: 1,
    }
    .write(out)?;
    out[UDP_HEADER_LEN..UDP_HEADER_LEN + PCM_BYTES].copy_from_slice(pcm);
    Some(UDP_HEADER_LEN + PCM_BYTES)
}

/// Pack one control JSON body as a single `SCN1` datagram. Returns its length.
pub fn write_control(json: &[u8], out: &mut [u8]) -> Option<usize> {
    if json.is_empty() || json.len() > CONTROL_MAX_JSON {
        return None;
    }
    if out.len() < UDP_HEADER_LEN + json.len() {
        return None;
    }
    MediaHeader {
        kind: MediaKind::Control,
        seq: 0,
        frag_idx: 0,
        frag_cnt: 1,
    }
    .write(out)?;
    out[UDP_HEADER_LEN..UDP_HEADER_LEN + json.len()].copy_from_slice(json);
    Some(UDP_HEADER_LEN + json.len())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CmdKind {
    Hello,
    Health,
    Look,
    Spin,
    Stop,
    Home,
    Rgb,
    Ptt,
    Media,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Request {
    pub id: u32,
    pub cmd: CmdKind,
    #[serde(default)]
    pub yaw_deg: Option<f32>,
    #[serde(default)]
    pub pitch_deg: Option<f32>,
    #[serde(default)]
    pub speed: Option<u16>,
    #[serde(default)]
    pub yaw_vel: Option<i16>,
    #[serde(default)]
    pub r: Option<u8>,
    #[serde(default)]
    pub g: Option<u8>,
    #[serde(default)]
    pub b: Option<u8>,
    #[serde(default)]
    pub on: Option<bool>,
    #[serde(default)]
    pub camera: Option<bool>,
    #[serde(default)]
    pub audio: Option<bool>,
}

impl Request {
    pub fn new(cmd: CmdKind) -> Self {
        Self {
            id: 0,
            cmd,
            yaw_deg: None,
            pitch_deg: None,
            speed: None,
            yaw_vel: None,
            r: None,
            g: None,
            b: None,
            on: None,
            camera: None,
            audio: None,
        }
    }

    pub fn look_speed(&self) -> u16 {
        self.speed.unwrap_or(DEFAULT_LOOK_SPEED)
    }
}

#[cfg(feature = "std")]
mod assemble {
    use super::{jpeg_frag_count, MediaHeader, MediaKind, JPEG_REASSEMBLY_MS};
    use alloc::vec::Vec;
    use std::time::{Duration, Instant};

    /// Collects JPEG UDP fragments; missing/late pieces drop the whole frame.
    pub struct JpegAssembler {
        seq: Option<u16>,
        parts: Vec<Option<Vec<u8>>>,
        started: Option<Instant>,
    }

    impl Default for JpegAssembler {
        fn default() -> Self {
            Self::new()
        }
    }

    impl JpegAssembler {
        pub fn new() -> Self {
            Self {
                seq: None,
                parts: Vec::new(),
                started: None,
            }
        }

        pub fn push(&mut self, header: MediaHeader, payload: &[u8]) -> Option<Vec<u8>> {
            if header.kind != MediaKind::Jpeg {
                return None;
            }
            let now = Instant::now();
            let stale = match (self.seq, self.started) {
                (Some(seq), Some(started)) => {
                    seq != header.seq
                        || now.duration_since(started) > Duration::from_millis(JPEG_REASSEMBLY_MS)
                }
                _ => true,
            };
            if stale {
                self.reset(header.frag_cnt);
                self.seq = Some(header.seq);
                self.started = Some(now);
            }
            if self.parts.len() != header.frag_cnt as usize {
                // Declared fragment count does not match the in-flight frame.
                self.reset(header.frag_cnt);
                self.seq = Some(header.seq);
                self.started = Some(now);
            }
            let slot = header.frag_idx as usize;
            if slot >= self.parts.len() {
                return None;
            }
            self.parts[slot] = Some(payload.to_vec());
            if self.parts.iter().all(|part| part.is_some()) {
                let mut frame = Vec::new();
                for part in self.parts.drain(..) {
                    frame.extend_from_slice(&part.expect("checked"));
                }
                self.seq = None;
                self.started = None;
                Some(frame)
            } else {
                None
            }
        }

        fn reset(&mut self, frag_cnt: u16) {
            self.parts.clear();
            self.parts.resize(frag_cnt as usize, None);
        }
    }

    impl JpegAssembler {
        pub fn expected_frags(len: usize) -> u16 {
            jpeg_frag_count(len)
        }
    }
}

#[cfg(feature = "std")]
pub use assemble::JpegAssembler;

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::{vec, vec::Vec};
    fn roundtrip_request(json: &str) -> Request {
        serde_json::from_str(json).expect("serde_json")
    }

    #[test]
    fn parses_look_default_speed() {
        let request = roundtrip_request(r#"{"id":1,"cmd":"look","yaw_deg":10.5,"pitch_deg":45.0}"#);
        assert_eq!(request.id, 1);
        assert_eq!(request.cmd, CmdKind::Look);
        assert_eq!(request.yaw_deg, Some(10.5));
        assert_eq!(request.look_speed(), 500);
    }

    #[test]
    fn json_core_parses_hello() {
        let raw = br#"{"id":7,"cmd":"hello"}"#;
        let (request, consumed) = serde_json_core::from_slice::<Request>(raw).unwrap();
        assert_eq!(consumed, raw.len());
        assert_eq!(request.cmd, CmdKind::Hello);
        assert_eq!(request.id, 7);
    }

    #[test]
    fn control_roundtrip() {
        let json = br#"{"id":5,"cmd":"look","yaw_deg":1.0,"pitch_deg":45.0}"#;
        let mut packet = [0u8; UDP_MAX_PACKET];
        let len = write_control(json, &mut packet).unwrap();
        assert_eq!(packet[4], 4);
        let (header, payload) = MediaHeader::parse(&packet[..len]).unwrap();
        assert_eq!(header.kind, MediaKind::Control);
        assert_eq!(header.frag_idx, 0);
        assert_eq!(header.frag_cnt, 1);
        assert_eq!(payload, json);
    }

    #[test]
    fn control_rejects_bad_framing() {
        let mut packet = [0u8; UDP_MAX_PACKET];
        let len = write_control(b"{}", &mut packet).unwrap();
        packet[8..10].copy_from_slice(&1u16.to_le_bytes());
        packet[10..12].copy_from_slice(&2u16.to_le_bytes());
        assert!(MediaHeader::parse(&packet[..len]).is_none());

        // Empty payload.
        let mut empty = [0u8; UDP_HEADER_LEN];
        MediaHeader {
            kind: MediaKind::Control,
            seq: 0,
            frag_idx: 0,
            frag_cnt: 1,
        }
        .write(&mut empty)
        .unwrap();
        assert!(MediaHeader::parse(&empty).is_none());
        assert!(write_control(&[], &mut packet).is_none());
    }

    #[test]
    fn control_kind_byte() {
        assert_eq!(MediaKind::from_u8(4), Some(MediaKind::Control));
        assert_eq!(MediaKind::from_u8(5), None);
    }

    #[test]
    fn json_core_parses_media() {
        let raw = br#"{"id":3,"cmd":"media","camera":true,"audio":false}"#;
        let (request, consumed) = serde_json_core::from_slice::<Request>(raw).unwrap();
        assert_eq!(consumed, raw.len());
        assert_eq!(request.cmd, CmdKind::Media);
        assert_eq!(request.camera, Some(true));
        assert_eq!(request.audio, Some(false));
    }

    #[test]
    fn media_header_endianness() {
        let mut packet = [0u8; UDP_HEADER_LEN + 4];
        let written = MediaHeader {
            kind: MediaKind::Jpeg,
            seq: 0x0201,
            frag_idx: 2,
            frag_cnt: 4,
        }
        .write(&mut packet)
        .unwrap();
        assert_eq!(written, 12);
        assert_eq!(&packet[..4], b"SCN1");
        assert_eq!(packet[4], 1);
        assert_eq!(packet[5], 0);
        assert_eq!(&packet[6..8], &[0x01, 0x02]);
        let (header, payload) = MediaHeader::parse(&packet[..12]).unwrap();
        assert_eq!(header.seq, 0x0201);
        assert_eq!(header.frag_idx, 2);
        assert_eq!(header.frag_cnt, 4);
        assert!(payload.is_empty());
    }

    #[test]
    fn pcm_rejects_wrong_size() {
        let mut packet = [0u8; UDP_HEADER_LEN + 8];
        MediaHeader {
            kind: MediaKind::PcmUp,
            seq: 1,
            frag_idx: 0,
            frag_cnt: 1,
        }
        .write(&mut packet)
        .unwrap();
        assert!(MediaHeader::parse(&packet).is_none());
    }

    #[test]
    fn jpeg_fragments_cover_payload() {
        let jpeg = vec![7u8; UDP_MAX_PAYLOAD + 30];
        assert_eq!(jpeg_frag_count(jpeg.len()), 2);
        let mut a = [0u8; UDP_MAX_PACKET];
        let mut b = [0u8; UDP_MAX_PACKET];
        let na = write_jpeg_fragment(9, &jpeg, 0, &mut a).unwrap();
        let nb = write_jpeg_fragment(9, &jpeg, 1, &mut b).unwrap();
        let (_, pa) = MediaHeader::parse(&a[..na]).unwrap();
        let (_, pb) = MediaHeader::parse(&b[..nb]).unwrap();
        assert_eq!(pa.len(), UDP_MAX_PAYLOAD);
        assert_eq!(pb.len(), 30);
        let mut out = Vec::new();
        out.extend_from_slice(pa);
        out.extend_from_slice(pb);
        assert_eq!(out, jpeg);
    }
}

#[cfg(all(test, feature = "std"))]
mod assemble_tests {
    use super::*;
    use alloc::vec;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn assembles_in_order() {
        let jpeg = vec![1, 2, 3, 4, 5];
        let mut packet = [0u8; UDP_MAX_PACKET];
        let n = write_jpeg_fragment(1, &jpeg, 0, &mut packet).unwrap();
        let (header, payload) = MediaHeader::parse(&packet[..n]).unwrap();
        let mut assembler = JpegAssembler::new();
        let got = assembler.push(header, payload).expect("single fragment");
        assert_eq!(got, jpeg);
    }

    #[test]
    fn drops_incomplete_when_seq_changes() {
        let first = vec![9u8; UDP_MAX_PAYLOAD + 1];
        let second = vec![8u8; 16];
        let mut packet = [0u8; UDP_MAX_PACKET];
        let mut assembler = JpegAssembler::new();
        let n = write_jpeg_fragment(1, &first, 0, &mut packet).unwrap();
        let (header, payload) = MediaHeader::parse(&packet[..n]).unwrap();
        assert!(assembler.push(header, payload).is_none());
        let n = write_jpeg_fragment(2, &second, 0, &mut packet).unwrap();
        let (header, payload) = MediaHeader::parse(&packet[..n]).unwrap();
        let got = assembler.push(header, payload).unwrap();
        assert_eq!(got, second);
    }

    #[test]
    fn missing_fragment_never_completes() {
        let jpeg = vec![3u8; UDP_MAX_PAYLOAD * 2];
        let mut packet = [0u8; UDP_MAX_PACKET];
        let n = write_jpeg_fragment(4, &jpeg, 1, &mut packet).unwrap();
        let (header, payload) = MediaHeader::parse(&packet[..n]).unwrap();
        let mut assembler = JpegAssembler::new();
        assert!(assembler.push(header, payload).is_none());
    }

    #[test]
    fn timeout_drops_partial_frame() {
        let jpeg = vec![4u8; UDP_MAX_PAYLOAD + 8];
        let mut packet = [0u8; UDP_MAX_PACKET];
        let mut assembler = JpegAssembler::new();
        let n = write_jpeg_fragment(5, &jpeg, 0, &mut packet).unwrap();
        let (header, payload) = MediaHeader::parse(&packet[..n]).unwrap();
        assert!(assembler.push(header, payload).is_none());
        thread::sleep(Duration::from_millis(JPEG_REASSEMBLY_MS + 20));
        let n = write_jpeg_fragment(5, &jpeg, 1, &mut packet).unwrap();
        let (header, payload) = MediaHeader::parse(&packet[..n]).unwrap();
        // Same seq after timeout starts a new (still incomplete) collection.
        assert!(assembler.push(header, payload).is_none());
    }
}
