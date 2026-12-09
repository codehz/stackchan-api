//! Device-hop framing: `SCN1` UDP datagrams carry binary control (kind 4) and media.
//!
//! One socket on [`CONTROL_PORT`] serves both. Control datagrams are single
//! fragments of one protocol version ([`CONTROL_VERSION`]) bounded by
//! [`CONTROL_MAX_PAYLOAD`]; nobody length-prefixes them. See [`control`] for the
//! body encoding.
//!
//! `no_std` by default. Enable `std` for the JPEG reassembler used by the relay.

#![no_std]

#[cfg(any(test, feature = "alloc"))]
extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

pub mod control;

pub const CONTROL_PORT: u16 = 3232;
pub const MEDIA_PORT: u16 = 3232;
/// The only control protocol version either side speaks. Bump on any
/// incompatible change; never negotiate, never parse a second version.
pub const CONTROL_VERSION: u8 = 3;
/// Largest control body (tag + id + fields): a fully populated health reply.
pub const CONTROL_MAX_PAYLOAD: usize = 65;
pub const UDP_HEADER_LEN: usize = 12;
pub const UDP_MAX_PAYLOAD: usize = 1200;
pub const UDP_MAX_PACKET: usize = UDP_HEADER_LEN + UDP_MAX_PAYLOAD;
pub const PCM_BYTES: usize = 640;
pub const JPEG_REASSEMBLY_MS: u64 = 400;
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
        out[5] = if self.kind == MediaKind::Control {
            CONTROL_VERSION
        } else {
            0
        };
        out[6..8].copy_from_slice(&self.seq.to_le_bytes());
        out[8..10].copy_from_slice(&self.frag_idx.to_le_bytes());
        out[10..12].copy_from_slice(&self.frag_cnt.to_le_bytes());
        Some(UDP_HEADER_LEN)
    }

    pub fn parse(packet: &[u8]) -> Option<(Self, &[u8])> {
        let (raw, payload) = parse_framing(packet)?;
        match raw.kind {
            MediaKind::Control => {
                if raw.version != CONTROL_VERSION {
                    return None;
                }
            }
            _ => {
                if raw.version != 0 {
                    return None;
                }
            }
        }
        Some((
            Self {
                kind: raw.kind,
                seq: raw.seq,
                frag_idx: raw.frag_idx,
                frag_cnt: raw.frag_cnt,
            },
            payload,
        ))
    }
}

/// `SCN1` framing before any version policy: the control entry point needs to
/// classify a handshake from a version it does not speak, which
/// [`MediaHeader::parse`] must not.
pub(crate) struct RawHeader {
    pub kind: MediaKind,
    pub version: u8,
    pub seq: u16,
    pub frag_idx: u16,
    pub frag_cnt: u16,
}

pub(crate) fn parse_framing(packet: &[u8]) -> Option<(RawHeader, &[u8])> {
    if packet.len() < UDP_HEADER_LEN {
        return None;
    }
    if packet[..4] != MAGIC {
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
            if seq != 0 || frag_idx != 0 || frag_cnt != 1 || payload.is_empty() {
                return None;
            }
            if payload.len() > CONTROL_MAX_PAYLOAD {
                return None;
            }
        }
        MediaKind::Jpeg => {}
    }
    Some((
        RawHeader {
            kind,
            version: packet[5],
            seq,
            frag_idx,
            frag_cnt,
        },
        payload,
    ))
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
    use super::control::{self, Command, ControlMessage, ErrorCode, Health, Pose, Reply, Ssid};
    use super::*;
    use alloc::{vec, vec::Vec};

    fn encode(message: &ControlMessage) -> Vec<u8> {
        let mut packet = [0u8; UDP_MAX_PACKET];
        let len = control::write_packet(message, &mut packet).expect("encode");
        packet[..len].to_vec()
    }

    fn decode(packet: &[u8]) -> Option<ControlMessage> {
        control::parse_packet(packet)
    }

    fn message(packet: &[u8]) -> ControlMessage {
        decode(packet).expect("decode")
    }

    fn body(packet: &[u8]) -> &[u8] {
        &packet[UDP_HEADER_LEN..]
    }

    fn request(id: u32, command: Command) -> ControlMessage {
        ControlMessage::Request { id, command }
    }

    fn reply(id: u32, reply: Reply) -> ControlMessage {
        ControlMessage::Reply { id, reply }
    }

    fn sparse_health() -> Health {
        Health {
            uptime_ms: 0x0102_0304_0506_0708,
            ssid: None,
            ipv4: None,
            rssi: None,
            battery_mv: None,
            pose: None,
            camera_ok: false,
            uplink: false,
            ptt: false,
            camera_power: false,
            audio_power: false,
            screen_on: false,
            servos: false,
        }
    }

    fn full_health() -> Health {
        Health {
            uptime_ms: 123_456,
            ssid: Some(Ssid::new(&[b'n'; 32]).unwrap()),
            ipv4: Some([192, 168, 1, 42]),
            rssi: Some(-53),
            battery_mv: Some(4012),
            pose: Some(Pose {
                yaw_deg: -12.5,
                pitch_deg: 45.0,
                spinning: true,
            }),
            camera_ok: true,
            uplink: true,
            ptt: false,
            camera_power: true,
            audio_power: true,
            screen_on: true,
            servos: true,
        }
    }

    #[test]
    fn hello_packet_golden() {
        let packet = encode(&request(1, Command::Hello));
        assert_eq!(
            packet,
            vec![
                0x53,
                0x43,
                0x4e,
                0x31,
                0x04,
                CONTROL_VERSION,
                0x00,
                0x00,
                0x00,
                0x00,
                0x01,
                0x00,
                0x01,
                0x01,
                0x00,
                0x00,
                0x00,
            ]
        );
        assert_eq!(packet.len(), UDP_HEADER_LEN + 5);
        assert_eq!(message(&packet), request(1, Command::Hello));
    }

    #[test]
    fn units_roundtrip_byte_exact() {
        let look = encode(&request(
            0x1122_3344,
            Command::Look {
                yaw_deg: -12.5,
                pitch_deg: 45.25,
                speed: 0x01F4,
            },
        ));
        let mut expected = vec![0x03, 0x44, 0x33, 0x22, 0x11];
        expected.extend_from_slice(&(-12.5f32).to_le_bytes());
        expected.extend_from_slice(&45.25f32.to_le_bytes());
        expected.extend_from_slice(&0x01F4u16.to_le_bytes());
        assert_eq!(body(&look), expected.as_slice());
        assert_eq!(look.len(), 27);
        assert_eq!(
            message(&look),
            request(
                0x1122_3344,
                Command::Look {
                    yaw_deg: -12.5,
                    pitch_deg: 45.25,
                    speed: 500,
                }
            )
        );

        let drive = encode(&request(
            7,
            Command::Drive {
                yaw_vel: -300,
                pitch_deg: 45.25,
            },
        ));
        assert_eq!(
            body(&drive),
            [0x0B, 7, 0, 0, 0, 0xD4, 0xFE, 0x00, 0x00, 0x35, 0x42]
        );
        assert_eq!(
            message(&drive),
            request(
                7,
                Command::Drive {
                    yaw_vel: -300,
                    pitch_deg: 45.25
                }
            )
        );
        let short = encode(&request(
            7,
            Command::Drive {
                yaw_vel: -300,
                pitch_deg: 45.25,
            },
        ));
        assert_eq!(
            decode(&short[..short.len() - 2]),
            Some(ControlMessage::MissingArgs { id: 7 })
        );

        assert_eq!(
            message(&encode(&request(9, Command::Health))),
            request(9, Command::Health)
        );
        assert_eq!(
            message(&encode(&request(9, Command::Stop))),
            request(9, Command::Stop)
        );
        assert_eq!(
            message(&encode(&request(9, Command::Home))),
            request(9, Command::Home)
        );
        assert_eq!(
            message(&encode(&request(3, Command::Rgb { r: 1, g: 2, b: 3 }))),
            request(3, Command::Rgb { r: 1, g: 2, b: 3 })
        );
        assert_eq!(
            message(&encode(&request(3, Command::Ptt { on: true }))),
            request(3, Command::Ptt { on: true })
        );
        assert_eq!(
            body(&encode(&request(3, Command::Ptt { on: false }))),
            [0x08, 3, 0, 0, 0, 0]
        );
        assert_eq!(
            message(&encode(&request(11, Command::Still))),
            request(11, Command::Still)
        );
        assert_eq!(
            body(&encode(&request(11, Command::Still))),
            [0x0A, 11, 0, 0, 0]
        );
    }

    #[test]
    fn media_flags_bitmap() {
        for (camera, audio, flags) in [
            (false, false, 0x00u8),
            (true, false, 0x01),
            (false, true, 0x02),
            (true, true, 0x03),
        ] {
            let command = Command::Media { camera, audio };
            let packet = encode(&request(4, command));
            assert_eq!(body(&packet), [0x09, 4, 0, 0, 0, flags]);
            assert_eq!(message(&packet), request(4, command));
        }
    }

    #[test]
    fn replies_roundtrip() {
        assert_eq!(
            message(&encode(&reply(11, Reply::Ack))),
            reply(11, Reply::Ack)
        );
        let pose = Pose {
            yaw_deg: 10.5,
            pitch_deg: -3.25,
            spinning: true,
        };
        let packet = encode(&reply(12, Reply::Pose(pose)));
        assert_eq!(body(&packet)[0], 0x81);
        assert_eq!(message(&packet), reply(12, Reply::Pose(pose)));

        for code in [
            ErrorCode::Cmd,
            ErrorCode::Servo,
            ErrorCode::Rgb,
            ErrorCode::Camera,
            ErrorCode::Audio,
            ErrorCode::RateLimited,
        ] {
            let packet = encode(&reply(13, Reply::Error(code)));
            assert_eq!(body(&packet), [0x83, 13, 0, 0, 0, code as u8]);
            assert_eq!(message(&packet), reply(13, Reply::Error(code)));
        }
    }

    #[test]
    fn health_sparse_and_full() {
        let sparse = encode(&reply(2, Reply::Health(sparse_health())));
        assert_eq!(sparse.len(), UDP_HEADER_LEN + 15);
        assert_eq!(body(&sparse)[0], 0x82);
        assert_eq!(&body(&sparse)[1..5], &[2, 0, 0, 0]);
        assert_eq!(
            &body(&sparse)[5..13],
            &0x0102_0304_0506_0708u64.to_le_bytes()
        );
        assert_eq!(body(&sparse)[13], 0);
        assert_eq!(body(&sparse)[14], 0);
        assert_eq!(message(&sparse), reply(2, Reply::Health(sparse_health())));

        let full = encode(&reply(2, Reply::Health(full_health())));
        assert_eq!(body(&full).len(), CONTROL_MAX_PAYLOAD);
        assert_eq!(full.len(), UDP_HEADER_LEN + CONTROL_MAX_PAYLOAD);
        assert_eq!(body(&full)[13], 0x1F);
        assert_eq!(body(&full)[14], 0x7B);
        assert_eq!(message(&full), reply(2, Reply::Health(full_health())));

        // A short SSID shrinks the body; absent fields cost nothing.
        let mut some = full_health();
        some.ssid = Some(Ssid::new(b"lan").unwrap());
        some.pose = None;
        let packet = encode(&reply(2, Reply::Health(some)));
        assert_eq!(body(&packet).len(), 15 + 4 + 4 + 2 + 2);
        assert_eq!(message(&packet), reply(2, Reply::Health(some)));
    }

    #[test]
    fn health_event_has_no_id() {
        let packet = encode(&ControlMessage::HealthEvent(full_health()));
        assert_eq!(body(&packet)[0], 0x90);
        assert_eq!(body(&packet)[1], full_health().uptime_ms as u8);
        assert_eq!(message(&packet), ControlMessage::HealthEvent(full_health()));
    }

    #[test]
    fn pose_event_has_no_id() {
        let pose = Pose {
            yaw_deg: -12.5,
            pitch_deg: 45.0,
            spinning: true,
        };
        let packet = encode(&ControlMessage::PoseEvent(pose));
        assert_eq!(packet.len(), UDP_HEADER_LEN + 10);
        let mut expected = vec![0x91];
        expected.extend_from_slice(&(-12.5f32).to_le_bytes());
        expected.extend_from_slice(&(45.0f32).to_le_bytes());
        expected.push(1);
        assert_eq!(body(&packet), expected.as_slice());
        assert_eq!(message(&packet), ControlMessage::PoseEvent(pose));
        assert_eq!(decode(&packet[..packet.len() - 1]), None);
    }

    #[test]
    fn length_bounds_and_short_output() {
        assert_eq!(encode(&request(1, Command::Hello)).len(), 17);
        let look = request(
            1,
            Command::Look {
                yaw_deg: 0.0,
                pitch_deg: 45.0,
                speed: DEFAULT_LOOK_SPEED,
            },
        );
        let mut exact = [0u8; 27];
        assert_eq!(control::write_packet(&look, &mut exact), Some(27));
        let mut short = [0u8; 26];
        assert_eq!(control::write_packet(&look, &mut short), None);
        assert_eq!(codec_len(&look), 27);

        let health = reply(1, Reply::Health(full_health()));
        let mut exact = [0u8; 77];
        assert_eq!(control::write_packet(&health, &mut exact), Some(77));
        let mut short = [0u8; 76];
        assert_eq!(control::write_packet(&health, &mut short), None);
        assert_eq!(codec_len(&health), 77);
    }

    fn codec_len(message: &ControlMessage) -> usize {
        encode(message).len()
    }

    #[test]
    fn receive_only_messages_never_written() {
        let mut packet = [0u8; UDP_MAX_PACKET];
        for message in [
            ControlMessage::IncompatibleHello { id: 1, received: 2 },
            ControlMessage::MissingArgs { id: 1 },
            ControlMessage::VersionMismatch {
                id: 1,
                supported: CONTROL_VERSION.wrapping_add(1),
            },
        ] {
            assert_eq!(control::write_packet(&message, &mut packet), None);
        }
        let mismatch = ControlMessage::VersionMismatch {
            id: 5,
            supported: CONTROL_VERSION,
        };
        let len = control::write_packet(&mismatch, &mut packet).unwrap();
        assert_eq!(len, 17);
        assert_eq!(packet[5], CONTROL_VERSION);
        assert_eq!(&packet[UDP_HEADER_LEN..len], &[0xFE, 5, 0, 0, 0]);
    }

    #[test]
    fn handshake_envelopes() {
        let foreign = CONTROL_VERSION.wrapping_add(1);
        let hello = vec![
            b'S', b'C', b'N', b'1', 0x04, foreign, 0, 0, 0, 0, 1, 0, 0x01, 1, 0, 0, 0,
        ];
        assert_eq!(
            decode(&hello),
            Some(ControlMessage::IncompatibleHello {
                id: 1,
                received: foreign
            })
        );
        let mut mismatch = hello.clone();
        mismatch[12] = 0xFE;
        assert_eq!(
            decode(&mismatch),
            Some(ControlMessage::VersionMismatch {
                id: 1,
                supported: foreign
            })
        );
        // Version 0 is the retired JSON protocol in both directions.
        let mut packet = hello.clone();
        packet[5] = 0;
        assert_eq!(decode(&packet), None);
        let mut packet = mismatch.clone();
        packet[5] = 0;
        assert_eq!(decode(&packet), None);
        // A same-version `0xFE` is not a version-1 message.
        let mut packet = mismatch.clone();
        packet[5] = CONTROL_VERSION;
        assert_eq!(decode(&packet), None);
        // The body must be exactly tag + id.
        let mut long = hello.clone();
        long.push(0);
        assert_eq!(decode(&long), None);
        let mut short = hello.clone();
        short.pop();
        assert_eq!(decode(&short), None);
        // Only the two handshake tags survive a foreign version byte.
        let mut other = hello.clone();
        other[12] = 0x03;
        assert_eq!(decode(&other), None);
        let mut other = hello.clone();
        other[12] = 0x82;
        assert_eq!(decode(&other), None);
    }

    #[test]
    fn foreign_version_bodies_rejected() {
        let mut packet = encode(&request(
            1,
            Command::Look {
                yaw_deg: 1.0,
                pitch_deg: 45.0,
                speed: 500,
            },
        ));
        packet[5] = CONTROL_VERSION.wrapping_add(1);
        assert_eq!(decode(&packet), None);
        let mut packet = encode(&reply(1, Reply::Health(full_health())));
        packet[5] = CONTROL_VERSION.wrapping_add(1);
        assert_eq!(decode(&packet), None);
    }

    #[test]
    fn old_json_never_parses() {
        let json = br#"{"id":1,"cmd":"hello"}"#;
        let mut packet = [0u8; UDP_MAX_PACKET];
        MediaHeader {
            kind: MediaKind::Control,
            seq: 0,
            frag_idx: 0,
            frag_cnt: 1,
        }
        .write(&mut packet)
        .unwrap();
        packet[5] = 0;
        packet[UDP_HEADER_LEN..UDP_HEADER_LEN + json.len()].copy_from_slice(json);
        let len = UDP_HEADER_LEN + json.len();
        assert_eq!(decode(&packet[..len]), None);
        assert!(MediaHeader::parse(&packet[..len]).is_none());
        packet[5] = CONTROL_VERSION;
        assert_eq!(decode(&packet[..len]), None);
    }

    #[test]
    fn framing_rejects_bad_seq_and_fragments() {
        let packet = encode(&request(1, Command::Hello));
        for (offset, bytes) in [(6usize, [1u8, 0]), (8, [1, 0]), (10, [2, 0])] {
            let mut broken = packet.clone();
            broken[offset..offset + 2].copy_from_slice(&bytes);
            assert_eq!(decode(&broken), None);
        }
        let mut wrong_kind = packet.clone();
        wrong_kind[4] = 1;
        assert_eq!(decode(&wrong_kind), None);
        assert!(MediaHeader::parse(&wrong_kind).is_none());
    }

    #[test]
    fn short_arguments_classified() {
        let look = encode(&request(
            42,
            Command::Look {
                yaw_deg: 1.0,
                pitch_deg: 45.0,
                speed: 500,
            },
        ));
        // Drop the last speed byte: complete id, short parameters.
        let cut = &look[..look.len() - 1];
        assert_eq!(decode(cut), Some(ControlMessage::MissingArgs { id: 42 }));
        // Truncated id is not even a message.
        assert_eq!(decode(&look[..UDP_HEADER_LEN + 3]), None);
        assert_eq!(
            decode(&look[..UDP_HEADER_LEN + 5]),
            Some(ControlMessage::MissingArgs { id: 42 })
        );
        // Truncated Hello id must not wake anything.
        let hello = encode(&request(1, Command::Hello));
        assert_eq!(decode(&hello[..UDP_HEADER_LEN + 3]), None);
        // MissingArgs is only for parameter tags, and only for short packets.
        assert_eq!(
            decode(&encode(&reply(42, Reply::Error(ErrorCode::Cmd)))[..UDP_HEADER_LEN + 4]),
            None
        );
    }

    #[test]
    fn invalid_field_values_dropped() {
        // Trailing bytes.
        let mut trailing = encode(&request(1, Command::Hello));
        trailing.push(0);
        assert_eq!(decode(&trailing), None);

        // Presence and state reserved bits.
        let mut health = encode(&reply(1, Reply::Health(sparse_health())));
        health[UDP_HEADER_LEN + 13] = 0x20;
        assert_eq!(decode(&health), None);
        let mut health = encode(&reply(1, Reply::Health(sparse_health())));
        health[UDP_HEADER_LEN + 14] = 0x80;
        assert_eq!(decode(&health), None);

        // Boolean must be 0/1.
        let mut on = encode(&request(1, Command::Ptt { on: true }));
        *on.last_mut().unwrap() = 2;
        assert_eq!(decode(&on), None);

        // Media reserved bits.
        let mut media = encode(&request(
            1,
            Command::Media {
                camera: true,
                audio: false,
            },
        ));
        *media.last_mut().unwrap() = 0x04;
        assert_eq!(decode(&media), None);

        // Unknown error code (first value past the defined ones).
        let mut error = encode(&reply(1, Reply::Error(ErrorCode::Cmd)));
        *error.last_mut().unwrap() = 7;
        assert_eq!(decode(&error), None);

        // SSID length out of 1..=32.
        let mut health = encode(&reply(1, Reply::Health(full_health())));
        health[UDP_HEADER_LEN + 15] = 0;
        assert_eq!(decode(&health), None);
        let mut health = encode(&reply(1, Reply::Health(full_health())));
        health[UDP_HEADER_LEN + 15] = 33;
        assert_eq!(decode(&health), None);

        // Non-finite angles in either direction.
        let mut look = encode(&request(
            1,
            Command::Look {
                yaw_deg: 1.0,
                pitch_deg: 45.0,
                speed: 500,
            },
        ));
        look[UDP_HEADER_LEN + 5..UDP_HEADER_LEN + 9].copy_from_slice(&f32::NAN.to_le_bytes());
        assert_eq!(decode(&look), None);
        let mut packet = [0u8; UDP_MAX_PACKET];
        assert_eq!(
            control::write_packet(
                &request(
                    1,
                    Command::Look {
                        yaw_deg: f32::INFINITY,
                        pitch_deg: 45.0,
                        speed: 500,
                    }
                ),
                &mut packet
            ),
            None
        );
    }

    #[test]
    fn unknown_tag_dropped() {
        let mut packet = encode(&request(1, Command::Hello));
        packet[UDP_HEADER_LEN] = 0x0C;
        assert_eq!(decode(&packet), None);
        let mut packet = encode(&request(1, Command::Hello));
        packet[UDP_HEADER_LEN] = 0xFE;
        assert_eq!(decode(&packet), None);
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

        // Media byte 5 stays zero and a non-zero value is rejected.
        packet[5] = 1;
        assert!(MediaHeader::parse(&packet[..12]).is_none());

        let mut control = [0u8; UDP_HEADER_LEN + 5];
        MediaHeader {
            kind: MediaKind::Control,
            seq: 0,
            frag_idx: 0,
            frag_cnt: 1,
        }
        .write(&mut control)
        .unwrap();
        assert_eq!(control[5], CONTROL_VERSION);
        assert_eq!(control[6..8], [0, 0]);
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
