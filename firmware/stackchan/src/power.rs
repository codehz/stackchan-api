//! Media rails, backlight-adjacent flags, and session-down deep idle.
//!
//! Host `media` toggles camera/audio. Deep idle (no control session) also cuts
//! all three camera rails, RGB, servo VM EN and allows Wi-Fi modem sleep. Peer
//! replace is not deep idle.

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};

use critical_section::Mutex;
use esp_println::println;

use crate::audio;
use crate::bsp;
use crate::camera;
use crate::hud;
use crate::motion;
use crate::net;

static DEEP: AtomicBool = AtomicBool::new(false);
static SAVED_POSE: Mutex<RefCell<Option<(f32, f32)>>> = Mutex::new(RefCell::new(None));

pub async fn set_media(camera_on: bool, audio_on: bool) -> Result<(), &'static str> {
    if camera_on {
        camera::set_enabled(true).await?;
    } else {
        let _ = camera::set_enabled(false).await;
    }
    if audio_on {
        audio::set_enabled(true).await?;
    } else {
        let _ = audio::set_enabled(false).await;
    }
    Ok(())
}

pub async fn enter_deep_idle() {
    if DEEP.swap(true, Ordering::AcqRel) {
        return;
    }
    println!("power: deep idle");
    if let Ok(pose) = motion::refresh_pose().await {
        critical_section::with(|cs| {
            *SAVED_POSE.borrow_ref_mut(cs) = Some((pose.yaw_deg, pose.pitch_deg));
        });
    }
    let _ = motion::stop().await;
    audio::force_ptt_off();
    let _ = camera::set_enabled(false).await;
    let _ = audio::set_enabled(false).await;
    if let Err(error) = bsp::i2c::set_rgb(0, 0, 0).await {
        println!("power: rgb off failed: {error:?}");
    }
    if let Err(error) = bsp::i2c::disable_servo_power().await {
        println!("power: servo rail off failed: {error:?}");
    } else {
        hud::set_servos(false);
    }
    // Cut the camera last: every earlier step needs I²C, and an unpowered
    // GC0308 can clamp the shared SCCB bus.
    println!("power: cutting camera rails");
    if let Err(error) = bsp::i2c::set_camera_power(false).await {
        println!("power: camera rails off failed: {error:?}");
    } else {
        println!("power: camera rails off");
    }
    net::set_modem_sleep(true);
}

pub async fn leave_deep_idle() {
    if !DEEP.swap(false, Ordering::AcqRel) {
        return;
    }
    println!("power: leave deep idle");
    // Restore the camera rails before any other I²C: a clamped SCCB bus would
    // make the AXP itself unreachable.
    println!("power: restoring camera rails");
    if let Err(error) = bsp::i2c::set_camera_power(true).await {
        println!("power: camera rails on failed: {error:?}");
    } else {
        println!("power: camera rails on");
    }
    net::set_modem_sleep(false);
    match bsp::i2c::ensure_servo_power().await {
        Ok(cycled) => {
            hud::set_servos(true);
            // The rail was off, so the SCS0009 are still booting (~0.7 s past
            // the latch) and their torque/limits are RAM-only. Wait for a
            // answering bus and re-apply that state before the pose restore.
            if cycled && let Err(error) = motion::restore_after_power_cycle().await {
                println!("power: servo restore failed: {error:?}");
            }
        }
        Err(error) => println!("power: servo rail on failed: {error:?}"),
    }
    let saved = critical_section::with(|cs| *SAVED_POSE.borrow_ref(cs));
    if let Some((yaw, pitch)) = saved
        && let Err(error) = motion::look(yaw, pitch, 500).await
    {
        println!("power: restore pose failed: {error:?}");
    }
}

pub async fn on_wifi_lost() {
    enter_deep_idle().await;
}
