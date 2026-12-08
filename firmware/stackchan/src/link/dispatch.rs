//! Hop command dispatch. Hardware work goes through motion/audio/power/bsp.
//!
//! The caller owns the session (the source of the last `hello`), so `hello`
//! here only answers with health; media goes back to that same address.

use esp_println::println;
use stackchan_proto::{CmdKind, Request};

use super::reply::{Frame, fail, health_reply, motion_fail, ok, pose_reply};
use crate::audio;
use crate::hud;
use crate::motion;
use crate::power;

pub(super) async fn dispatch(request: Request, ptt: &mut bool) -> Frame {
    match request.cmd {
        CmdKind::Hello => health_reply(request.id),
        CmdKind::Health => health_reply(request.id),
        CmdKind::Look => {
            hud::activity();
            let (Some(yaw), Some(pitch)) = (request.yaw_deg, request.pitch_deg) else {
                return fail(request.id, "cmd");
            };
            match motion::look(yaw, pitch, request.look_speed()).await {
                Ok(pose) => pose_reply(request.id, pose),
                Err(error) => motion_fail(request.id, error),
            }
        }
        CmdKind::Spin => {
            hud::activity();
            let Some(yaw_vel) = request.yaw_vel else {
                return fail(request.id, "cmd");
            };
            match motion::spin(yaw_vel).await {
                Ok(()) => match motion::refresh_pose().await {
                    Ok(pose) => pose_reply(request.id, pose),
                    Err(error) => motion_fail(request.id, error),
                },
                Err(error) => motion_fail(request.id, error),
            }
        }
        CmdKind::Stop => {
            hud::activity();
            match motion::stop().await {
                Ok(pose) => pose_reply(request.id, pose),
                Err(error) => motion_fail(request.id, error),
            }
        }
        CmdKind::Home => {
            hud::activity();
            match motion::home().await {
                Ok(pose) => pose_reply(request.id, pose),
                Err(error) => motion_fail(request.id, error),
            }
        }
        CmdKind::Rgb => {
            hud::activity();
            let (Some(r), Some(g), Some(b)) = (request.r, request.g, request.b) else {
                return fail(request.id, "cmd");
            };
            match crate::bsp::i2c::set_rgb(r, g, b).await {
                Ok(()) => ok(request.id),
                Err(rgb_error) => {
                    println!("link: rgb failed: {rgb_error:?}");
                    fail(request.id, "rgb")
                }
            }
        }
        CmdKind::Ptt => {
            hud::activity();
            let Some(on) = request.on else {
                return fail(request.id, "cmd");
            };
            if on && !audio::wanted() {
                return fail(request.id, "audio");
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
            ok(request.id)
        }
        CmdKind::Media => {
            let (Some(camera), Some(audio_on)) = (request.camera, request.audio) else {
                return fail(request.id, "cmd");
            };
            match power::set_media(camera, audio_on).await {
                Ok(()) => ok(request.id),
                Err(code) => fail(request.id, code),
            }
        }
    }
}
