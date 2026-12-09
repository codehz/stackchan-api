//! Binary control bodies for the `SCN1` kind-4 hop, protocol version
//! [`CONTROL_VERSION`].
//!
//! Control datagrams keep the shared framing: kind 4, one fragment, `seq = 0`,
//! and byte 5 carries the protocol version. Version `0` (the retired JSON body)
//! is never accepted; media kinds keep byte 5 at zero. Any incompatible change
//! to a tag, field encoding or meaning bumps [`CONTROL_VERSION`] — there is no
//! negotiation and no second parser.
//!
//! A current-version body starts with a tag byte, then (except for unsolicited
//! events) a `u32` little-endian id, then exactly the fields of that tag. Integers are
//! little-endian, `f32` is IEEE-754 little-endian and must be finite, `bool` is
//! 0/1, reserved bits are zero, and a packet must be consumed whole. The UDP
//! datagram length is the only length prefix.
//!
//! The two handshake envelopes are version-independent and deliberately tiny:
//! Hello (`0x01`, body `tag + id`) and version mismatch (`0xFE`, body
//! `tag + id`, with byte 5 of the header naming the sender's version). They are
//! the only packets decoded without a version match. `0xFE` is not a version-1
//! message: it is the answer to a Hello this side could not speak.

use crate::{MediaHeader, MediaKind, CONTROL_MAX_PAYLOAD, CONTROL_VERSION, UDP_HEADER_LEN};

const TAG_HELLO: u8 = 0x01;
const TAG_HEALTH: u8 = 0x02;
const TAG_LOOK: u8 = 0x03;
const TAG_DRIVE: u8 = 0x0B;
const TAG_STOP: u8 = 0x05;
const TAG_HOME: u8 = 0x06;
const TAG_RGB: u8 = 0x07;
const TAG_PTT: u8 = 0x08;
const TAG_MEDIA: u8 = 0x09;
const TAG_STILL: u8 = 0x0A;
const TAG_ACK: u8 = 0x80;
const TAG_POSE: u8 = 0x81;
const TAG_HEALTH_REPLY: u8 = 0x82;
const TAG_ERROR: u8 = 0x83;
const TAG_HEALTH_EVENT: u8 = 0x90;
const TAG_POSE_EVENT: u8 = 0x91;
const TAG_VERSION_MISMATCH: u8 = 0xFE;

const PRESENT_SSID: u8 = 1 << 0;
const PRESENT_IPV4: u8 = 1 << 1;
const PRESENT_RSSI: u8 = 1 << 2;
const PRESENT_BATTERY: u8 = 1 << 3;
const PRESENT_POSE: u8 = 1 << 4;
const PRESENT_ALL: u8 = PRESENT_SSID | PRESENT_IPV4 | PRESENT_RSSI | PRESENT_BATTERY | PRESENT_POSE;

const STATE_CAMERA_OK: u8 = 1 << 0;
const STATE_UPLINK: u8 = 1 << 1;
const STATE_PTT: u8 = 1 << 2;
const STATE_CAMERA_POWER: u8 = 1 << 3;
const STATE_AUDIO_POWER: u8 = 1 << 4;
const STATE_SCREEN_ON: u8 = 1 << 5;
const STATE_SERVOS: u8 = 1 << 6;
const STATE_ALL: u8 = STATE_CAMERA_OK
    | STATE_UPLINK
    | STATE_PTT
    | STATE_CAMERA_POWER
    | STATE_AUDIO_POWER
    | STATE_SCREEN_ON
    | STATE_SERVOS;

/// Longest SSID carried in health.
pub const MAX_SSID: usize = 32;

/// Wi-Fi SSID as carried in health: 1..=32 raw bytes, owned by the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ssid {
    bytes: [u8; MAX_SSID],
    len: u8,
}

impl Ssid {
    pub fn new(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > MAX_SSID {
            return None;
        }
        let mut ssid = Self {
            bytes: [0; MAX_SSID],
            len: bytes.len() as u8,
        };
        ssid.bytes[..bytes.len()].copy_from_slice(bytes);
        Some(ssid)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

/// Servo pose in degrees, as reported by the device.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub spinning: bool,
}

/// Device health snapshot; absent measurements stay `None` and cost no bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Health {
    pub uptime_ms: u64,
    pub ssid: Option<Ssid>,
    pub ipv4: Option<[u8; 4]>,
    pub rssi: Option<i16>,
    pub battery_mv: Option<u16>,
    pub pose: Option<Pose>,
    pub camera_ok: bool,
    pub uplink: bool,
    pub ptt: bool,
    pub camera_power: bool,
    pub audio_power: bool,
    pub screen_on: bool,
    pub servos: bool,
}

/// Wire error code; the relay maps it to the short HTTP error string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ErrorCode {
    Cmd = 1,
    Servo = 2,
    Rgb = 3,
    Camera = 4,
    Audio = 5,
    /// A servo command arrived inside the device's admission window and was
    /// not executed. Additive: older relays drop the unknown code and retry.
    RateLimited = 6,
}

impl ErrorCode {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Cmd),
            2 => Some(Self::Servo),
            3 => Some(Self::Rgb),
            4 => Some(Self::Camera),
            5 => Some(Self::Audio),
            6 => Some(Self::RateLimited),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cmd => "cmd",
            Self::Servo => "servo",
            Self::Rgb => "rgb",
            Self::Camera => "camera",
            Self::Audio => "audio",
            Self::RateLimited => "rate_limited",
        }
    }
}

/// Relay-to-device requests. Every field is present by construction; a short
/// packet never becomes a command with made-up defaults.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Hello,
    Health,
    Look {
        yaw_deg: f32,
        pitch_deg: f32,
        speed: u16,
    },
    Drive {
        yaw_vel: i16,
        pitch_deg: f32,
    },
    Stop,
    Home,
    Rgb {
        r: u8,
        g: u8,
        b: u8,
    },
    Ptt {
        on: bool,
    },
    Media {
        camera: bool,
        audio: bool,
    },
    Still,
}

impl Command {
    /// Tag of the success reply this command expects (`0x80`/`0x81`/`0x82`).
    pub fn success_tag(self) -> u8 {
        match self {
            Self::Look { .. } | Self::Drive { .. } | Self::Stop | Self::Home => TAG_POSE,
            Self::Rgb { .. } | Self::Ptt { .. } | Self::Media { .. } | Self::Still => TAG_ACK,
            Self::Hello | Self::Health => TAG_HEALTH_REPLY,
        }
    }
}

/// Device-to-relay replies. `Error` is the only unsuccessful one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reply {
    Ack,
    Pose(Pose),
    Health(Health),
    Error(ErrorCode),
}

impl Reply {
    pub fn tag(self) -> u8 {
        match self {
            Self::Ack => TAG_ACK,
            Self::Pose(_) => TAG_POSE,
            Self::Health(_) => TAG_HEALTH_REPLY,
            Self::Error(_) => TAG_ERROR,
        }
    }
}

/// One decoded control datagram.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ControlMessage {
    Request {
        id: u32,
        command: Command,
    },
    Reply {
        id: u32,
        reply: Reply,
    },
    /// Periodic 1 Hz health push; it carries no id.
    HealthEvent(Health),
    /// Pose push when the measured angle or `spinning` flag changes; no id.
    PoseEvent(Pose),
    /// A Hello (or the answer to one) from a peer speaking another version.
    VersionMismatch {
        id: u32,
        supported: u8,
    },
    /// An otherwise valid Hello sent under a version this side does not speak.
    /// Receive-side classification only; never written.
    IncompatibleHello {
        id: u32,
        received: u8,
    },
    /// A known request tag whose parameters stop short. The relay answers the
    /// active session with `Error(Cmd)`; nothing is dispatched. Never written.
    MissingArgs {
        id: u32,
    },
}

/// Encode `message` as one complete `SCN1` datagram. Returns its length.
///
/// Fails on a short buffer, non-finite angles, an SSID that does not fit, and
/// on the receive-only classifications.
pub fn write_packet(message: &ControlMessage, out: &mut [u8]) -> Option<usize> {
    if out.len() < UDP_HEADER_LEN + 2 {
        return None;
    }
    let mut writer = Writer {
        buf: out,
        pos: UDP_HEADER_LEN,
    };
    encode(message, &mut writer)?;
    let end = writer.pos;
    if end - UDP_HEADER_LEN > CONTROL_MAX_PAYLOAD {
        return None;
    }
    MediaHeader {
        kind: MediaKind::Control,
        seq: 0,
        frag_idx: 0,
        frag_cnt: 1,
    }
    .write(out)?;
    Some(end)
}

/// Decode one control datagram, framing and version included.
///
/// Anything not exactly one valid message of this protocol version (or one of
/// the two version-independent handshake envelopes) yields `None`; callers drop
/// the packet without side effects.
pub fn parse_packet(packet: &[u8]) -> Option<ControlMessage> {
    let (raw, body) = crate::parse_framing(packet)?;
    if raw.kind != MediaKind::Control {
        return None;
    }
    match raw.version {
        CONTROL_VERSION => decode_body(body),
        0 => None,
        version => decode_handshake(version, body),
    }
}

/// `Hello` and `0xFE` under a foreign version byte; both bodies are `tag + id`.
fn decode_handshake(version: u8, body: &[u8]) -> Option<ControlMessage> {
    if body.len() != 5 {
        return None;
    }
    let id = u32::from_le_bytes([body[1], body[2], body[3], body[4]]);
    match body[0] {
        TAG_HELLO => Some(ControlMessage::IncompatibleHello {
            id,
            received: version,
        }),
        TAG_VERSION_MISMATCH => Some(ControlMessage::VersionMismatch {
            id,
            supported: version,
        }),
        _ => None,
    }
}

fn decode_body(body: &[u8]) -> Option<ControlMessage> {
    let (&tag, rest) = body.split_first()?;
    match tag {
        TAG_HELLO => request_without_args(rest, Command::Hello),
        TAG_HEALTH => request_without_args(rest, Command::Health),
        TAG_STOP => request_without_args(rest, Command::Stop),
        TAG_HOME => request_without_args(rest, Command::Home),
        TAG_LOOK => request_with(rest, |r| {
            Ok(Command::Look {
                yaw_deg: r.f32()?,
                pitch_deg: r.f32()?,
                speed: r.u16()?,
            })
        }),
        TAG_DRIVE => request_with(rest, |r| {
            Ok(Command::Drive {
                yaw_vel: r.i16()?,
                pitch_deg: r.f32()?,
            })
        }),
        TAG_RGB => request_with(rest, |r| {
            Ok(Command::Rgb {
                r: r.u8()?,
                g: r.u8()?,
                b: r.u8()?,
            })
        }),
        TAG_PTT => request_with(rest, |r| Ok(Command::Ptt { on: r.bool()? })),
        TAG_MEDIA => request_with(rest, |r| {
            let flags = r.u8()?;
            if flags & !0b11 != 0 {
                return Err(ReadError::Bad);
            }
            Ok(Command::Media {
                camera: flags & 0b01 != 0,
                audio: flags & 0b10 != 0,
            })
        }),
        TAG_STILL => request_without_args(rest, Command::Still),
        TAG_ACK => reply_without_args(rest, Reply::Ack),
        TAG_POSE => reply_with(rest, |r| Ok(Reply::Pose(decode_pose(r)?))),
        TAG_HEALTH_REPLY => reply_with(rest, |r| Ok(Reply::Health(decode_health(r)?))),
        TAG_ERROR => reply_with(rest, |r| {
            let code = ErrorCode::from_u8(r.u8()?).ok_or(ReadError::Bad)?;
            Ok(Reply::Error(code))
        }),
        TAG_HEALTH_EVENT => {
            let mut reader = Reader::new(rest);
            let health = decode_health(&mut reader).ok()?;
            reader.done().then_some(ControlMessage::HealthEvent(health))
        }
        TAG_POSE_EVENT => {
            let mut reader = Reader::new(rest);
            let pose = decode_pose(&mut reader).ok()?;
            reader.done().then_some(ControlMessage::PoseEvent(pose))
        }
        _ => None,
    }
}

fn read_id(rest: &[u8]) -> Option<(u32, &[u8])> {
    if rest.len() < 4 {
        return None;
    }
    let id = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
    Some((id, &rest[4..]))
}

fn request_without_args(rest: &[u8], command: Command) -> Option<ControlMessage> {
    let (id, args) = read_id(rest)?;
    args.is_empty()
        .then_some(ControlMessage::Request { id, command })
}

fn reply_without_args(rest: &[u8], reply: Reply) -> Option<ControlMessage> {
    let (id, args) = read_id(rest)?;
    args.is_empty()
        .then_some(ControlMessage::Reply { id, reply })
}

/// A request whose tag carries parameters: a complete id with short parameters
/// is [`ControlMessage::MissingArgs`]; an invalid value or trailing byte drops.
fn request_with(
    rest: &[u8],
    decode: impl FnOnce(&mut Reader<'_>) -> Result<Command, ReadError>,
) -> Option<ControlMessage> {
    let (id, args) = read_id(rest)?;
    let mut reader = Reader::new(args);
    match decode(&mut reader) {
        Ok(command) if reader.done() => Some(ControlMessage::Request { id, command }),
        Ok(_) => None,
        Err(ReadError::Short) => Some(ControlMessage::MissingArgs { id }),
        Err(ReadError::Bad) => None,
    }
}

fn reply_with(
    rest: &[u8],
    decode: impl FnOnce(&mut Reader<'_>) -> Result<Reply, ReadError>,
) -> Option<ControlMessage> {
    let (id, args) = read_id(rest)?;
    let mut reader = Reader::new(args);
    match decode(&mut reader) {
        Ok(reply) if reader.done() => Some(ControlMessage::Reply { id, reply }),
        _ => None,
    }
}

fn decode_health(reader: &mut Reader<'_>) -> Result<Health, ReadError> {
    let uptime_ms = reader.u64()?;
    let present = reader.u8()?;
    let state = reader.u8()?;
    if present & !PRESENT_ALL != 0 || state & !STATE_ALL != 0 {
        return Err(ReadError::Bad);
    }
    let ssid = if present & PRESENT_SSID != 0 {
        let len = reader.u8()?;
        if len == 0 || len as usize > MAX_SSID {
            return Err(ReadError::Bad);
        }
        Some(Ssid::new(reader.take(len as usize)?).ok_or(ReadError::Bad)?)
    } else {
        None
    };
    let ipv4 = if present & PRESENT_IPV4 != 0 {
        let octets = reader.take(4)?;
        Some([octets[0], octets[1], octets[2], octets[3]])
    } else {
        None
    };
    let rssi = if present & PRESENT_RSSI != 0 {
        Some(reader.i16()?)
    } else {
        None
    };
    let battery_mv = if present & PRESENT_BATTERY != 0 {
        Some(reader.u16()?)
    } else {
        None
    };
    let pose = if present & PRESENT_POSE != 0 {
        Some(decode_pose(reader)?)
    } else {
        None
    };
    Ok(Health {
        uptime_ms,
        ssid,
        ipv4,
        rssi,
        battery_mv,
        pose,
        camera_ok: state & STATE_CAMERA_OK != 0,
        uplink: state & STATE_UPLINK != 0,
        ptt: state & STATE_PTT != 0,
        camera_power: state & STATE_CAMERA_POWER != 0,
        audio_power: state & STATE_AUDIO_POWER != 0,
        screen_on: state & STATE_SCREEN_ON != 0,
        servos: state & STATE_SERVOS != 0,
    })
}

fn encode(message: &ControlMessage, out: &mut Writer<'_>) -> Option<()> {
    match message {
        ControlMessage::Request { id, command } => {
            out.u8(request_tag(*command))?;
            out.u32(*id)?;
            encode_command_fields(*command, out)
        }
        ControlMessage::Reply { id, reply } => {
            out.u8(reply.tag())?;
            out.u32(*id)?;
            encode_reply_fields(*reply, out)
        }
        ControlMessage::HealthEvent(health) => {
            out.u8(TAG_HEALTH_EVENT)?;
            encode_health(health, out)
        }
        ControlMessage::PoseEvent(pose) => {
            out.u8(TAG_POSE_EVENT)?;
            encode_pose(*pose, out)
        }
        ControlMessage::VersionMismatch { id, supported } => {
            // Byte 5 is always this side's version, so an advert for any other
            // version would be a lie.
            if *supported != CONTROL_VERSION {
                return None;
            }
            out.u8(TAG_VERSION_MISMATCH)?;
            out.u32(*id)
        }
        ControlMessage::IncompatibleHello { .. } | ControlMessage::MissingArgs { .. } => None,
    }
}

fn request_tag(command: Command) -> u8 {
    match command {
        Command::Hello => TAG_HELLO,
        Command::Health => TAG_HEALTH,
        Command::Look { .. } => TAG_LOOK,
        Command::Drive { .. } => TAG_DRIVE,
        Command::Stop => TAG_STOP,
        Command::Home => TAG_HOME,
        Command::Rgb { .. } => TAG_RGB,
        Command::Ptt { .. } => TAG_PTT,
        Command::Media { .. } => TAG_MEDIA,
        Command::Still => TAG_STILL,
    }
}

fn encode_command_fields(command: Command, out: &mut Writer<'_>) -> Option<()> {
    match command {
        Command::Hello | Command::Health | Command::Stop | Command::Home | Command::Still => {
            Some(())
        }
        Command::Look {
            yaw_deg,
            pitch_deg,
            speed,
        } => {
            out.f32(yaw_deg)?;
            out.f32(pitch_deg)?;
            out.u16(speed)
        }
        Command::Drive { yaw_vel, pitch_deg } => {
            out.i16(yaw_vel)?;
            out.f32(pitch_deg)
        }
        Command::Rgb { r, g, b } => {
            out.u8(r)?;
            out.u8(g)?;
            out.u8(b)
        }
        Command::Ptt { on } => out.u8(u8::from(on)),
        Command::Media { camera, audio } => out.u8(u8::from(camera) | (u8::from(audio) << 1)),
    }
}

fn encode_reply_fields(reply: Reply, out: &mut Writer<'_>) -> Option<()> {
    match reply {
        Reply::Ack => Some(()),
        Reply::Pose(pose) => encode_pose(pose, out),
        Reply::Health(health) => encode_health(&health, out),
        Reply::Error(code) => out.u8(code as u8),
    }
}

fn decode_pose(reader: &mut Reader<'_>) -> Result<Pose, ReadError> {
    Ok(Pose {
        yaw_deg: reader.f32()?,
        pitch_deg: reader.f32()?,
        spinning: reader.bool()?,
    })
}

fn encode_pose(pose: Pose, out: &mut Writer<'_>) -> Option<()> {
    out.f32(pose.yaw_deg)?;
    out.f32(pose.pitch_deg)?;
    out.u8(u8::from(pose.spinning))
}

fn encode_health(health: &Health, out: &mut Writer<'_>) -> Option<()> {
    let mut present = 0u8;
    if health.ssid.is_some() {
        present |= PRESENT_SSID;
    }
    if health.ipv4.is_some() {
        present |= PRESENT_IPV4;
    }
    if health.rssi.is_some() {
        present |= PRESENT_RSSI;
    }
    if health.battery_mv.is_some() {
        present |= PRESENT_BATTERY;
    }
    if health.pose.is_some() {
        present |= PRESENT_POSE;
    }
    let mut state = 0u8;
    if health.camera_ok {
        state |= STATE_CAMERA_OK;
    }
    if health.uplink {
        state |= STATE_UPLINK;
    }
    if health.ptt {
        state |= STATE_PTT;
    }
    if health.camera_power {
        state |= STATE_CAMERA_POWER;
    }
    if health.audio_power {
        state |= STATE_AUDIO_POWER;
    }
    if health.screen_on {
        state |= STATE_SCREEN_ON;
    }
    if health.servos {
        state |= STATE_SERVOS;
    }
    out.u64(health.uptime_ms)?;
    out.u8(present)?;
    out.u8(state)?;
    if let Some(ssid) = health.ssid {
        let bytes = ssid.as_bytes();
        out.u8(bytes.len() as u8)?;
        out.bytes(bytes)?;
    }
    if let Some(octets) = health.ipv4 {
        out.bytes(&octets)?;
    }
    if let Some(rssi) = health.rssi {
        out.i16(rssi)?;
    }
    if let Some(millivolts) = health.battery_mv {
        out.u16(millivolts)?;
    }
    if let Some(pose) = health.pose {
        out.f32(pose.yaw_deg)?;
        out.f32(pose.pitch_deg)?;
        out.u8(u8::from(pose.spinning))?;
    }
    Some(())
}

#[derive(Clone, Copy)]
enum ReadError {
    /// The packet ended inside a field.
    Short,
    /// The bytes were present but not a legal value.
    Bad,
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn done(&self) -> bool {
        self.pos == self.buf.len()
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ReadError> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|end| *end <= self.buf.len())
            .ok_or(ReadError::Short)?;
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, ReadError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, ReadError> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn i16(&mut self) -> Result<i16, ReadError> {
        Ok(self.u16()? as i16)
    }

    fn u32(&mut self) -> Result<u32, ReadError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, ReadError> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn f32(&mut self) -> Result<f32, ReadError> {
        let value = f32::from_bits(self.u32()?);
        if value.is_finite() {
            Ok(value)
        } else {
            Err(ReadError::Bad)
        }
    }

    fn bool(&mut self) -> Result<bool, ReadError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(ReadError::Bad),
        }
    }
}

struct Writer<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl Writer<'_> {
    fn write(&mut self, len: usize) -> Option<&mut [u8]> {
        let end = self.pos.checked_add(len)?;
        if end > self.buf.len() {
            return None;
        }
        let slice = &mut self.buf[self.pos..end];
        self.pos = end;
        Some(slice)
    }

    fn bytes(&mut self, bytes: &[u8]) -> Option<()> {
        self.write(bytes.len())?.copy_from_slice(bytes);
        Some(())
    }

    fn u8(&mut self, value: u8) -> Option<()> {
        self.write(1)?[0] = value;
        Some(())
    }

    fn u16(&mut self, value: u16) -> Option<()> {
        self.write(2)?.copy_from_slice(&value.to_le_bytes());
        Some(())
    }

    fn i16(&mut self, value: i16) -> Option<()> {
        self.u16(value as u16)
    }

    fn u32(&mut self, value: u32) -> Option<()> {
        self.write(4)?.copy_from_slice(&value.to_le_bytes());
        Some(())
    }

    fn u64(&mut self, value: u64) -> Option<()> {
        self.write(8)?.copy_from_slice(&value.to_le_bytes());
        Some(())
    }

    fn f32(&mut self, value: f32) -> Option<()> {
        if !value.is_finite() {
            return None;
        }
        self.u32(value.to_bits())
    }
}
