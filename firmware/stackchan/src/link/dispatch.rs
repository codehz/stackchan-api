//! Hop command dispatch. Hardware work goes through motion/audio/power/bsp.
//!
//! The caller owns the session (the source of the last `hello`), so `hello`
//! and `health` here only answer with a health snapshot; media goes back to
//! that same address. Every request field is present by construction: a short
//! packet never reaches this function.

use esp_println::println;
use stackchan_proto::control::{Command, ErrorCode, Reply};

use super::reply::{health_snapshot, motion_fail, wire_pose};
use crate::audio;
use crate::hud;
use crate::motion;
use crate::power;

pub(super) async fn dispatch(command: Command, ptt: &mut bool) -> Reply {
    match command {
        Command::Hello | Command::Health => Reply::Health(health_snapshot()),
        Command::Look {
            yaw_deg,
            pitch_deg,
            speed,
        } => {
            hud::activity();
            match motion::look(yaw_deg, pitch_deg, speed).await {
                Ok(pose) => Reply::Pose(wire_pose(pose)),
                Err(error) => motion_fail(error),
            }
        }
        Command::Drive { yaw_vel, pitch_deg } => {
            hud::activity();
            match motion::drive(yaw_vel, pitch_deg).await {
                Ok(()) => match motion::refresh_pose().await {
                    Ok(pose) => Reply::Pose(wire_pose(pose)),
                    Err(error) => motion_fail(error),
                },
                Err(error) => motion_fail(error),
            }
        }
        Command::Stop => {
            hud::activity();
            match motion::stop().await {
                Ok(pose) => Reply::Pose(wire_pose(pose)),
                Err(error) => motion_fail(error),
            }
        }
        Command::Home => {
            hud::activity();
            match motion::home().await {
                Ok(pose) => Reply::Pose(wire_pose(pose)),
                Err(error) => motion_fail(error),
            }
        }
        Command::Rgb { r, g, b } => {
            hud::activity();
            let _ = crate::bsp::i2c::reassert_power_rails().await;
            match crate::bsp::i2c::set_rgb(r, g, b).await {
                Ok(()) => Reply::Ack,
                Err(rgb_error) => {
                    println!("link: rgb failed: {rgb_error:?}");
                    Reply::Error(ErrorCode::Rgb)
                }
            }
        }
        Command::Ptt { on } => {
            hud::activity();
            if on && !audio::wanted() {
                return Reply::Error(ErrorCode::Audio);
            }
            if on {
                if !*ptt {
                    *ptt = true;
                    audio::ptt_begin();
                }
            } else if *ptt {
                *ptt = false;
                audio::ptt_end();
            }
            Reply::Ack
        }
        Command::Media {
            camera,
            audio: audio_on,
        } => {
            hud::activity();
            println!("link: media camera={camera} audio={audio_on}");
            match power::set_media(camera, audio_on).await {
                Ok(()) => Reply::Ack,
                Err("camera") => Reply::Error(ErrorCode::Camera),
                Err("audio") => Reply::Error(ErrorCode::Audio),
                Err(other) => {
                    // Keep the local string off the wire; the host only sees a code.
                    println!("link: media failed: {other}");
                    Reply::Error(ErrorCode::Cmd)
                }
            }
        }
        Command::Still => {
            hud::activity();
            println!("link: still");
            match crate::camera::capture_still().await {
                Ok(()) => Reply::Ack,
                Err(_) => Reply::Error(ErrorCode::Camera),
            }
        }
    }
}
