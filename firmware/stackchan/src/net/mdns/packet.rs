//! Minimal mDNS (RFC 6762) and DNS-SD (RFC 6763) responder for the v1
//! service set: `stackchan.local` plus `_stackchan._tcp.local`.
//!
//! Only what the viewer needs is implemented: answer A/PTR/SRV/TXT queries
//! for our names, and emit an unsolicited announcement. There is no conflict
//! detection, no probing, and no caching.

use core::net::Ipv4Addr;

pub const PORT: u16 = 5353;
pub const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);

pub const HOST_NAME: &[u8] = b"stackchan.local";
pub const SERVICE_NAME: &[u8] = b"_stackchan._tcp.local";
pub const INSTANCE_NAME: &[u8] = b"stackchan._stackchan._tcp.local";
pub const SERVICES_NAME: &[u8] = b"_services._dns-sd._udp.local";

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const TYPE_ANY: u16 = 255;

const CLASS_IN: u16 = 1;
const CLASS_CACHE_FLUSH: u16 = 0x8000;
const CLASS_UNICAST_RESPONSE: u16 = 0x8000;
const CLASS_MASK: u16 = 0x7FFF;

const TTL_HOST: u32 = 120;
const TTL_SERVICE: u32 = 4500;
const CONTROL_PORT: u16 = stackchan_proto::CONTROL_PORT;
const TXT_UDP: &[u8] = b"\x08udp=3232";
const MAX_NAME_LEN: usize = 64;
const MAX_NAME_JUMPS: u8 = 8;

pub struct Response {
    pub len: usize,
    /// The querier asked for a unicast response (QU bit).
    pub unicast: bool,
}

/// Builds a response to an mDNS query, or returns `None` when the packet is
/// not a query we answer.
pub fn build_response(query: &[u8], ip: Ipv4Addr, reply: &mut [u8]) -> Option<Response> {
    if query.len() < 12 || reply.len() < 12 {
        return None;
    }
    // QR bit set: this is a response, not a query.
    if query[2] & 0x80 != 0 {
        return None;
    }
    let question_count = u16::from_be_bytes([query[4], query[5]]);
    if question_count == 0 {
        return None;
    }

    let mut read = 12;
    let mut write = 12;
    let mut answers = 0u16;
    let mut unicast = false;

    for question in 0..question_count {
        let mut name = [0u8; MAX_NAME_LEN];
        let (next, name_len) = read_name(query, read, &mut name)?;
        read = next;
        if read + 4 > query.len() {
            return None;
        }
        let qtype = u16::from_be_bytes([query[read], query[read + 1]]);
        let qclass = u16::from_be_bytes([query[read + 2], query[read + 3]]);
        read += 4;

        if question == 0 {
            unicast = qclass & CLASS_UNICAST_RESPONSE != 0;
        }
        if qclass & CLASS_MASK != CLASS_IN {
            continue;
        }
        answers += add_answers(
            reply,
            &mut write,
            &name[..name_len],
            qtype,
            ip,
        )?;
    }

    if answers == 0 {
        return None;
    }

    reply[0..2].copy_from_slice(&query[0..2]);
    if !unicast {
        // Multicast responses use a zero transaction ID.
        reply[0..2].fill(0);
    }
    reply[2..4].copy_from_slice(&0x8400u16.to_be_bytes()); // QR=1, AA=1
    reply[4..6].fill(0); // no question echo
    reply[6..8].copy_from_slice(&answers.to_be_bytes());
    reply[8..12].fill(0);

    Some(Response {
        len: write,
        unicast,
    })
}

/// Builds an unsolicited announcement with PTR, SRV, TXT and A records.
pub fn build_announcement(ip: Ipv4Addr, reply: &mut [u8]) -> Option<usize> {
    if reply.len() < 12 {
        return None;
    }
    reply[0..12].fill(0);
    reply[2..4].copy_from_slice(&0x8400u16.to_be_bytes());

    let mut write = 12;

    let mut ptr = [0u8; MAX_NAME_LEN];
    let mut ptr_len = 0;
    write_name(&mut ptr, &mut ptr_len, INSTANCE_NAME)?;
    write_record(
        reply,
        &mut write,
        SERVICE_NAME,
        TYPE_PTR,
        CLASS_IN,
        TTL_SERVICE,
        &ptr[..ptr_len],
    )?;

    let mut srv = [0u8; MAX_NAME_LEN];
    srv[4..6].copy_from_slice(&CONTROL_PORT.to_be_bytes());
    let mut srv_len = 6;
    write_name(&mut srv, &mut srv_len, HOST_NAME)?;
    write_record(
        reply,
        &mut write,
        INSTANCE_NAME,
        TYPE_SRV,
        CLASS_IN | CLASS_CACHE_FLUSH,
        TTL_HOST,
        &srv[..srv_len],
    )?;

    write_record(
        reply,
        &mut write,
        INSTANCE_NAME,
        TYPE_TXT,
        CLASS_IN | CLASS_CACHE_FLUSH,
        TTL_HOST,
        TXT_UDP,
    )?;

    write_record(
        reply,
        &mut write,
        HOST_NAME,
        TYPE_A,
        CLASS_IN | CLASS_CACHE_FLUSH,
        TTL_HOST,
        &ip.octets(),
    )?;

    reply[6..8].copy_from_slice(&4u16.to_be_bytes());
    Some(write)
}

fn add_answers(
    reply: &mut [u8],
    write: &mut usize,
    qname: &[u8],
    qtype: u16,
    ip: Ipv4Addr,
) -> Option<u16> {
    let wants = |record_type: u16| qtype == record_type || qtype == TYPE_ANY;
    let mut answers = 0;

    if qname == HOST_NAME && wants(TYPE_A) {
        write_record(
            reply,
            write,
            HOST_NAME,
            TYPE_A,
            CLASS_IN | CLASS_CACHE_FLUSH,
            TTL_HOST,
            &ip.octets(),
        )?;
        answers += 1;
    } else if qname == SERVICE_NAME && wants(TYPE_PTR) {
        let mut rdata = [0u8; MAX_NAME_LEN];
        let mut rdata_len = 0;
        write_name(&mut rdata, &mut rdata_len, INSTANCE_NAME)?;
        write_record(
            reply,
            write,
            SERVICE_NAME,
            TYPE_PTR,
            CLASS_IN,
            TTL_SERVICE,
            &rdata[..rdata_len],
        )?;
        answers += 1;
    } else if qname == INSTANCE_NAME {
        if wants(TYPE_SRV) {
            let mut rdata = [0u8; MAX_NAME_LEN];
            rdata[4..6].copy_from_slice(&CONTROL_PORT.to_be_bytes());
            let mut rdata_len = 6;
            write_name(&mut rdata, &mut rdata_len, HOST_NAME)?;
            write_record(
                reply,
                write,
                INSTANCE_NAME,
                TYPE_SRV,
                CLASS_IN | CLASS_CACHE_FLUSH,
                TTL_HOST,
                &rdata[..rdata_len],
            )?;
            answers += 1;
        }
        if wants(TYPE_TXT) {
            write_record(
                reply,
                write,
                INSTANCE_NAME,
                TYPE_TXT,
                CLASS_IN | CLASS_CACHE_FLUSH,
                TTL_HOST,
                TXT_UDP,
            )?;
            answers += 1;
        }
    } else if qname == SERVICES_NAME && wants(TYPE_PTR) {
        let mut rdata = [0u8; MAX_NAME_LEN];
        let mut rdata_len = 0;
        write_name(&mut rdata, &mut rdata_len, SERVICE_NAME)?;
        write_record(
            reply,
            write,
            SERVICES_NAME,
            TYPE_PTR,
            CLASS_IN,
            TTL_SERVICE,
            &rdata[..rdata_len],
        )?;
        answers += 1;
    }

    Some(answers)
}

fn write_record(
    reply: &mut [u8],
    write: &mut usize,
    name: &[u8],
    record_type: u16,
    class: u16,
    ttl: u32,
    rdata: &[u8],
) -> Option<()> {
    write_name(reply, write, name)?;
    let mut header = [0u8; 10];
    header[0..2].copy_from_slice(&record_type.to_be_bytes());
    header[2..4].copy_from_slice(&class.to_be_bytes());
    header[4..8].copy_from_slice(&ttl.to_be_bytes());
    header[8..10].copy_from_slice(&(rdata.len() as u16).to_be_bytes());
    reply.get_mut(*write..*write + 10)?.copy_from_slice(&header);
    *write += 10;
    reply
        .get_mut(*write..*write + rdata.len())?
        .copy_from_slice(rdata);
    *write += rdata.len();
    Some(())
}

/// Writes a lower-case, uncompressed FQDN terminated by the root label.
fn write_name(buffer: &mut [u8], write: &mut usize, name: &[u8]) -> Option<()> {
    for label in name.split(|byte| *byte == b'.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        *buffer.get_mut(*write)? = label.len() as u8;
        *write += 1;
        buffer
            .get_mut(*write..*write + label.len())?
            .copy_from_slice(label);
        *write += label.len();
    }
    *buffer.get_mut(*write)? = 0;
    *write += 1;
    Some(())
}

/// Reads a (possibly compressed) name into `out`, lower-cased and without the
/// trailing dot. Returns the offset after the name in the original packet and
/// the lower-cased length.
fn read_name(message: &[u8], mut offset: usize, out: &mut [u8; MAX_NAME_LEN]) -> Option<(usize, usize)> {
    let mut next = 0;
    let mut jumped = false;
    let mut length = 0;
    let mut jumps = 0;

    loop {
        let byte = *message.get(offset)?;
        if byte == 0 {
            if !jumped {
                next = offset + 1;
            }
            return Some((next, length));
        }

        match byte & 0xC0 {
            0x00 => {
                let label_len = byte as usize;
                let start = offset + 1;
                let end = start.checked_add(label_len)?;
                let label = message.get(start..end)?;
                if length != 0 {
                    *out.get_mut(length)? = b'.';
                    length += 1;
                }
                for &byte in label {
                    *out.get_mut(length)? = byte.to_ascii_lowercase();
                    length += 1;
                }
                offset = end;
            }
            0xC0 => {
                let low = *message.get(offset + 1)?;
                let target = (((byte & 0x3F) as usize) << 8) | low as usize;
                if !jumped {
                    next = offset + 2;
                    jumped = true;
                }
                if target >= message.len() {
                    return None;
                }
                jumps += 1;
                if jumps > MAX_NAME_JUMPS {
                    return None;
                }
                offset = target;
            }
            _ => return None,
        }
    }
}
