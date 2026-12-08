//! Hand-built UDP control JSON replies. Keep codes short; never emit `anyhow` strings.

use core::fmt::Write as _;

use heapless::String;
use stackchan_proto::CONTROL_MAX_JSON;

use crate::audio;
use crate::hud;
use crate::motion::{self, Pose};

pub(super) type Frame = String<CONTROL_MAX_JSON>;

pub(super) fn ok(id: u32) -> Frame {
    let mut body = Frame::new();
    let _ = write!(&mut body, "{{\"id\":{id},\"ok\":true}}");
    body
}

pub(super) fn fail(id: u32, code: &str) -> Frame {
    let mut body = Frame::new();
    let _ = write!(
        &mut body,
        "{{\"id\":{id},\"ok\":false,\"error\":\"{code}\"}}"
    );
    body
}

pub(super) fn motion_fail(id: u32, error: motion::MotionError) -> Frame {
    esp_println::println!("link: motion error: {error:?}");
    fail(id, "servo")
}

pub(super) fn pose_reply(id: u32, pose: Pose) -> Frame {
    let mut body = Frame::new();
    let _ = write!(&mut body, "{{\"id\":{id},\"ok\":true,\"pose\":");
    write_pose(&mut body, pose.yaw_deg, pose.pitch_deg, pose.spinning);
    let _ = body.push('}');
    body
}

pub(super) fn health_reply(id: u32) -> Frame {
    let mut body = Frame::new();
    let _ = write!(&mut body, "{{\"id\":{id},\"ok\":true,");
    append_health(&mut body);
    let _ = body.push('}');
    body
}

pub(super) fn health_event() -> Frame {
    let mut body = Frame::new();
    let _ = body.push_str("{\"ev\":\"health\",");
    append_health(&mut body);
    let _ = body.push('}');
    body
}

fn write_pose(body: &mut Frame, yaw: f32, pitch: f32, spinning: bool) {
    let _ = write!(
        body,
        "{{\"yaw_deg\":{yaw:.1},\"pitch_deg\":{pitch:.1},\"spinning\":{spinning}}}"
    );
}

fn append_health(body: &mut Frame) {
    let status = hud::snapshot();
    let uptime = embassy_time::Instant::now().as_millis();
    let _ = write!(body, "\"uptime_ms\":{uptime},\"wifi\":{{");
    match status.ssid {
        Some(ssid) => {
            let _ = body.push_str("\"ssid\":");
            write_json_string(body, ssid.as_str());
        }
        None => {
            let _ = body.push_str("\"ssid\":null");
        }
    }
    let _ = body.push_str(",\"ip\":");
    match status.ip {
        Some(ip) => {
            let _ = write!(body, "\"{ip}\"");
        }
        None => {
            let _ = body.push_str("null");
        }
    }
    let _ = body.push_str(",\"rssi\":");
    match status.rssi {
        Some(rssi) => {
            let _ = write!(body, "{rssi}");
        }
        None => {
            let _ = body.push_str("null");
        }
    }
    let _ = body.push_str("},\"battery_mv\":");
    match status.battery_mv {
        Some(millivolts) => {
            let _ = write!(body, "{millivolts}");
        }
        None => {
            let _ = body.push_str("null");
        }
    }
    let _ = body.push_str(",\"pose\":");
    match (status.yaw_deg, status.pitch_deg) {
        (Some(yaw), Some(pitch)) => write_pose(body, yaw, pitch, status.spinning),
        _ => {
            let _ = body.push_str("null");
        }
    }
    let _ = write!(
        body,
        ",\"camera\":\"{}\",\"audio\":{{\"uplink\":{},\"ptt\":{}}},\"power\":{{\"camera\":{},\"audio\":{},\"screen\":{},\"servos\":{}}}",
        if status.camera_ok == Some(true) {
            "ok"
        } else {
            "fail"
        },
        audio::uplink_live(),
        audio::ptt_active(),
        status.camera_power,
        status.audio_power,
        status.screen_on,
        status.servos,
    );
}

fn write_json_string(out: &mut Frame, text: &str) {
    let _ = out.push('"');
    for character in text.chars() {
        match character {
            '"' => {
                let _ = out.push_str("\\\"");
            }
            '\\' => {
                let _ = out.push_str("\\\\");
            }
            control if (control as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", control as u32);
            }
            other => {
                let _ = out.push(other);
            }
        }
    }
    let _ = out.push('"');
}
