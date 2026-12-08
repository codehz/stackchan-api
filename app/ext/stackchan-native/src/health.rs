//! Hop health/pose as TS objects. Mapping lives here, not in `stackchan-link`.

use nsh_core::prelude::*;
use stackchan_link::HealthView;
use stackchan_proto::control::{Health as HopHealth, Pose as HopPose};

/// Degrees, one decimal place, as `/v1/health` printed them.
#[derive(Clone, Debug, PartialEq, JsObject)]
pub struct Pose {
    #[prop(rename = "yaw_deg")]
    pub yaw_deg: f64,
    #[prop(rename = "pitch_deg")]
    pub pitch_deg: f64,
    pub spinning: bool,
}

#[derive(Clone, Debug, PartialEq, JsObject)]
pub struct Wifi {
    #[prop(skip_none)]
    pub ssid: Option<String>,
    #[prop(skip_none)]
    pub ip: Option<String>,
    #[prop(skip_none)]
    pub rssi: Option<i16>,
}

#[derive(Clone, Debug, PartialEq, JsObject)]
pub struct Audio {
    pub uplink: bool,
    pub ptt: bool,
}

#[derive(Clone, Debug, PartialEq, JsObject)]
pub struct Power {
    pub camera: bool,
    pub audio: bool,
    pub screen: bool,
    pub servos: bool,
}

/// Device segment of `DESIGN.md` §6.2, snake_case at the JS edge.
#[derive(Clone, Debug, PartialEq, JsObject)]
pub struct Health {
    #[prop(rename = "uptime_ms")]
    pub uptime_ms: u64,
    pub wifi: Wifi,
    #[prop(rename = "battery_mv", skip_none)]
    pub battery_mv: Option<u16>,
    #[prop(skip_none)]
    pub pose: Option<Pose>,
    pub camera: String,
    pub audio: Audio,
    pub power: Power,
    #[prop(rename = "udp_rx")]
    pub udp_rx: u64,
    #[prop(rename = "udp_drops")]
    pub udp_drops: u64,
}

pub fn round_deg(deg: f32) -> f64 {
    (f64::from(deg) * 10.0).round_ties_even() / 10.0
}

pub fn map_pose(pose: HopPose) -> Pose {
    Pose {
        yaw_deg: round_deg(pose.yaw_deg),
        pitch_deg: round_deg(pose.pitch_deg),
        spinning: pose.spinning,
    }
}

pub fn map_health(view: HealthView, udp_rx: u64, udp_drops: u64) -> Health {
    let mut health = map_hop_health(view.health);
    health.udp_rx = udp_rx;
    health.udp_drops = udp_drops;
    health
}

fn map_hop_health(health: HopHealth) -> Health {
    Health {
        uptime_ms: health.uptime_ms,
        wifi: Wifi {
            ssid: health
                .ssid
                .map(|ssid| match core::str::from_utf8(ssid.as_bytes()) {
                    Ok(text) => text.to_owned(),
                    Err(_) => "<non-UTF-8>".to_owned(),
                }),
            ip: health
                .ipv4
                .map(|octets| format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3])),
            rssi: health.rssi,
        },
        battery_mv: health.battery_mv,
        pose: health.pose.map(map_pose),
        camera: if health.camera_ok {
            "ok".to_owned()
        } else {
            "fail".to_owned()
        },
        audio: Audio {
            uplink: health.uplink,
            ptt: health.ptt,
        },
        power: Power {
            camera: health.camera_power,
            audio: health.audio_power,
            screen: health.screen_on,
            servos: health.servos,
        },
        udp_rx: 0,
        udp_drops: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stackchan_proto::control::{Health as HopHealth, Pose as HopPose, Ssid};

    #[test]
    fn pose_rounds_one_decimal() {
        let pose = map_pose(HopPose {
            yaw_deg: 12.34,
            pitch_deg: 45.0,
            spinning: true,
        });
        assert_eq!(pose.yaw_deg, 12.3);
        assert_eq!(pose.pitch_deg, 45.0);
        assert!(pose.spinning);
    }

    #[test]
    fn health_maps_wifi_and_camera() {
        let health = map_hop_health(HopHealth {
            uptime_ms: 4242,
            ssid: Some(Ssid::new(b"lab").unwrap()),
            ipv4: Some([10, 0, 0, 7]),
            rssi: Some(-53),
            battery_mv: Some(4012),
            pose: Some(HopPose {
                yaw_deg: 12.34,
                pitch_deg: 45.0,
                spinning: false,
            }),
            camera_ok: true,
            uplink: true,
            ptt: false,
            camera_power: true,
            audio_power: true,
            screen_on: true,
            servos: true,
        });
        assert_eq!(health.wifi.ssid.as_deref(), Some("lab"));
        assert_eq!(health.wifi.ip.as_deref(), Some("10.0.0.7"));
        assert_eq!(health.camera, "ok");
        assert_eq!(health.pose.unwrap().yaw_deg, 12.3);
        assert_eq!(health.udp_rx, 0);
        assert_eq!(health.udp_drops, 0);
    }
}
