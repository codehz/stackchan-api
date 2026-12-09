//! Wire reply bodies sampled from local state: health snapshots and pose mapping.
//!
//! Health is sampled once per reply so a retry resends the same bytes; the
//! command that produced the reply is never re-run.

use stackchan_proto::control::{ErrorCode, Health, Pose, Reply, Ssid};

use crate::audio;
use crate::hud;
use crate::motion;

/// Current device state in wire form. Missing measurements stay absent instead
/// of being invented.
pub(super) fn health_snapshot() -> Health {
    let status = hud::snapshot();
    Health {
        uptime_ms: embassy_time::Instant::now().as_millis(),
        ssid: status.ssid.and_then(|ssid| Ssid::new(ssid.as_bytes())),
        ipv4: status.ip.map(|ip| ip.octets()),
        rssi: status.rssi,
        battery_mv: status.battery_mv,
        pose: match (status.yaw_deg, status.pitch_deg) {
            (Some(yaw), Some(pitch)) => Some(Pose {
                yaw_deg: yaw,
                pitch_deg: pitch,
                spinning: status.spinning,
            }),
            _ => None,
        },
        camera_ok: status.camera_ok == Some(true),
        uplink: audio::uplink_live(),
        ptt: audio::ptt_active(),
        camera_power: status.camera_power,
        audio_power: status.audio_power,
        screen_on: status.screen_on,
        servos: status.servos,
    }
}

pub(super) fn wire_pose(pose: motion::Pose) -> Pose {
    Pose {
        yaw_deg: pose.yaw_deg,
        pitch_deg: pose.pitch_deg,
        spinning: pose.spinning,
    }
}

pub(super) fn motion_fail(error: motion::MotionError) -> Reply {
    // Throttling is expected under load and must not spam the serial log.
    if matches!(error, motion::MotionError::RateLimited) {
        return Reply::Error(ErrorCode::RateLimited);
    }
    esp_println::println!("link: motion error: {error:?}");
    Reply::Error(ErrorCode::Servo)
}
