//! HTTP JSON for hop health/pose. Mapping lives here, not in `stackchan-link`.

use serde_json::{json, Value};
use stackchan_link::HealthView;
use stackchan_proto::control::{ErrorCode, Health, Pose, Reply};

pub fn health_json(view: &HealthView) -> Value {
    let mut body = health_value(&view.health);
    match view.id {
        Some(id) => {
            body["id"] = json!(id);
            body["ok"] = json!(true);
        }
        None => {
            body["ev"] = json!("health");
        }
    }
    body
}

fn health_value(health: &Health) -> Value {
    json!({
        "uptime_ms": health.uptime_ms,
        "wifi": {
            "ssid": health.ssid.map(|ssid| match core::str::from_utf8(ssid.as_bytes()) {
                Ok(text) => json!(text),
                Err(_) => json!("<non-UTF-8>"),
            }),
            "ip": health.ipv4.map(|octets| {
                format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3])
            }),
            "rssi": health.rssi,
        },
        "battery_mv": health.battery_mv,
        "pose": health.pose.map(pose_value),
        "camera": if health.camera_ok { "ok" } else { "fail" },
        "audio": { "uplink": health.uplink, "ptt": health.ptt },
        "power": {
            "camera": health.camera_power,
            "audio": health.audio_power,
            "screen": health.screen_on,
            "servos": health.servos,
        },
    })
}

/// One decimal place, as the retired device JSON printed it.
fn round_deg(deg: f32) -> f64 {
    (f64::from(deg) * 10.0).round_ties_even() / 10.0
}

pub fn pose_value(pose: Pose) -> Value {
    json!({
        "yaw_deg": round_deg(pose.yaw_deg),
        "pitch_deg": round_deg(pose.pitch_deg),
        "spinning": pose.spinning,
    })
}

/// The short HTTP error code for a device failure reply.
pub fn device_error(reply: &Reply) -> Option<String> {
    match reply {
        Reply::Error(code) => Some(code.as_str().to_string()),
        _ => None,
    }
}

/// The device coalesced the command away; callers may treat it as accepted.
pub fn rate_limited(reply: &Reply) -> bool {
    matches!(reply, Reply::Error(ErrorCode::RateLimited))
}

pub fn pose_body(reply: Reply) -> Value {
    match reply {
        Reply::Pose(pose) => pose_value(pose),
        _ => json!({}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stackchan_proto::control::{ErrorCode, Health, Ssid};

    fn sample_health() -> Health {
        Health {
            uptime_ms: 4242,
            ssid: Some(Ssid::new(b"lab").unwrap()),
            ipv4: Some([10, 0, 0, 7]),
            rssi: Some(-53),
            battery_mv: Some(4012),
            pose: Some(Pose {
                yaw_deg: 12.34,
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

    fn empty_health() -> Health {
        Health {
            uptime_ms: 0,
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

    fn empty_pose() -> Pose {
        Pose {
            yaw_deg: 0.0,
            pitch_deg: 45.0,
            spinning: false,
        }
    }

    #[test]
    fn health_json_keeps_http_shape() {
        let body = health_json(&HealthView {
            health: sample_health(),
            id: Some(7),
        });
        assert_eq!(body["id"], 7);
        assert_eq!(body["ok"], true);
        assert_eq!(body["uptime_ms"], 4242);
        assert_eq!(body["wifi"]["ssid"], "lab");
        assert_eq!(body["wifi"]["ip"], "10.0.0.7");
        assert_eq!(body["wifi"]["rssi"], -53);
        assert_eq!(body["battery_mv"], 4012);
        assert_eq!(body["pose"]["yaw_deg"], 12.3);
        assert_eq!(body["pose"]["pitch_deg"], 45.0);
        assert_eq!(body["pose"]["spinning"], true);
        assert_eq!(body["camera"], "ok");
        assert_eq!(body["audio"]["uplink"], true);
        assert_eq!(body["audio"]["ptt"], false);
        assert_eq!(body["power"]["camera"], true);
        assert_eq!(body["power"]["audio"], true);
        assert_eq!(body["power"]["screen"], true);
        assert_eq!(body["power"]["servos"], true);

        let mut non_utf8 = sample_health();
        non_utf8.ssid = Some(Ssid::new(&[0xFF, 0xFE]).unwrap());
        let event = health_json(&HealthView {
            health: non_utf8,
            id: None,
        });
        assert_eq!(event["ev"], "health");
        assert_eq!(event["wifi"]["ssid"], "<non-UTF-8>");
        assert!(event.get("id").is_none());
        assert!(event.get("ok").is_none());

        let empty = health_json(&HealthView {
            health: empty_health(),
            id: Some(8),
        });
        assert!(empty["wifi"]["ssid"].is_null());
        assert!(empty["wifi"]["ip"].is_null());
        assert!(empty["wifi"]["rssi"].is_null());
        assert!(empty["battery_mv"].is_null());
        assert!(empty["pose"].is_null());
        assert_eq!(empty["camera"], "fail");
        assert_eq!(empty["audio"]["uplink"], false);
        assert_eq!(empty["power"]["servos"], false);
    }

    #[test]
    fn device_error_maps_wire_codes() {
        assert_eq!(
            device_error(&Reply::Error(ErrorCode::Cmd)).as_deref(),
            Some("cmd")
        );
        assert_eq!(
            device_error(&Reply::Error(ErrorCode::Servo)).as_deref(),
            Some("servo")
        );
        assert_eq!(
            device_error(&Reply::Error(ErrorCode::Rgb)).as_deref(),
            Some("rgb")
        );
        assert_eq!(
            device_error(&Reply::Error(ErrorCode::Camera)).as_deref(),
            Some("camera")
        );
        assert_eq!(
            device_error(&Reply::Error(ErrorCode::Audio)).as_deref(),
            Some("audio")
        );
        assert_eq!(
            device_error(&Reply::Error(ErrorCode::RateLimited)).as_deref(),
            Some("rate_limited")
        );
        assert!(rate_limited(&Reply::Error(ErrorCode::RateLimited)));
        assert!(!rate_limited(&Reply::Ack));
        assert_eq!(device_error(&Reply::Ack), None);
        assert_eq!(device_error(&Reply::Pose(empty_pose())), None);
    }
}
