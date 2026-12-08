//! Media rails, backlight-adjacent flags, and TCP-down deep idle.
//!
//! Host `media` toggles camera/audio. Deep idle (no control TCP) also drops
//! RGB, servo VM EN and allows Wi-Fi modem sleep. Peer replace is not deep idle.

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};

use critical_section::Mutex;
use embassy_time::{Duration, Timer};
use esp_println::println;

use crate::audio;
use crate::bsp;
use crate::camera;
use crate::hud;
use crate::motion;
use crate::net;

static DEEP: AtomicBool = AtomicBool::new(false);
static SAVED_POSE: Mutex<RefCell<Option<(f32, f32)>>> = Mutex::new(RefCell::new(None));

pub async fn set_camera(on: bool) -> Result<(), &'static str> {
    camera::set_enabled(on).await
}

pub async fn set_audio(on: bool) -> Result<(), &'static str> {
    audio::set_enabled(on).await
}

pub async fn set_media(camera_on: bool, audio_on: bool) -> Result<(), &'static str> {
    if camera_on {
        set_camera(true).await?;
    } else {
        let _ = set_camera(false).await;
    }
    if audio_on {
        set_audio(true).await?;
    } else {
        let _ = set_audio(false).await;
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
    let _ = set_media(false, false).await;
    if let Err(error) = bsp::i2c::set_rgb(0, 0, 0).await {
        println!("power: rgb off failed: {error:?}");
    }
    if let Err(error) = bsp::i2c::disable_servo_power().await {
        println!("power: servo rail off failed: {error:?}");
    } else {
        hud::set_servos(false);
    }
    net::set_modem_sleep(true);
}

pub async fn leave_deep_idle() {
    if !DEEP.swap(false, Ordering::AcqRel) {
        return;
    }
    println!("power: leave deep idle");
    net::set_modem_sleep(false);
    match bsp::i2c::ensure_servo_power().await {
        Ok(_) => {
            hud::set_servos(true);
            Timer::after(Duration::from_millis(250)).await;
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
