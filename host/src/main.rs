//! Linux relay: one UDP hop to the device, HTTP + WebRTC to browsers/CLI.

mod encode;
mod health_json;
mod http;
mod pcm;
mod provision;
mod rtc;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use stackchan_link::Device;

use crate::http::App;
use crate::rtc::MediaHub;

#[derive(Parser)]
#[command(name = "stackchan-host", about = "Stack-chan LAN relay")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Serve {
        #[arg(long, default_value = "stackchan.local")]
        device: String,
        #[arg(long, default_value = "0.0.0.0:8080")]
        bind: String,
    },
    Health {
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        url: String,
    },
    Look {
        yaw: f32,
        pitch: f32,
        speed: Option<u16>,
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        url: String,
    },
    Drive {
        yaw_vel: i16,
        pitch: f32,
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        url: String,
    },
    Stop {
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        url: String,
    },
    Home {
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        url: String,
    },
    Rgb {
        r: u8,
        g: u8,
        b: u8,
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        url: String,
    },
    Snapshot {
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        url: String,
    },
    Capture {
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long, default_value_t = 2.0)]
        seconds: f32,
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        url: String,
    },
    /// Configure Wi-Fi over the device USB serial console.
    Wifi {
        #[command(subcommand)]
        action: WifiCommand,
    },
    Play {
        #[arg(long, default_value = "sine")]
        kind: String,
        #[arg(long, default_value_t = 1000.0)]
        hz: f64,
        #[arg(long, default_value_t = 4000.0)]
        end_hz: f64,
        #[arg(long, default_value_t = 2.0)]
        seconds: f32,
        #[arg(long, default_value_t = 0.2)]
        amplitude: f64,
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        url: String,
    },
}

#[derive(Subcommand)]
enum WifiCommand {
    /// Print the stored SSID (the password is only reported as set/unset).
    Show {
        /// USB serial port; auto-detects /dev/ttyACM* when omitted.
        #[arg(long)]
        port: Option<String>,
    },
    /// Store credentials and reboot so the device joins the network.
    Set {
        ssid: String,
        password: String,
        /// USB serial port; auto-detects /dev/ttyACM* when omitted.
        #[arg(long)]
        port: Option<String>,
        /// Seconds to wait for the new DHCP address (0 = return after reboot).
        #[arg(long, default_value_t = 20)]
        wait_ip: u64,
        /// Store without rebooting; the firmware applies it on the next boot.
        #[arg(long)]
        no_reboot: bool,
    },
    /// Erase stored credentials and reboot.
    Clear {
        /// USB serial port; auto-detects /dev/ttyACM* when omitted.
        #[arg(long)]
        port: Option<String>,
        /// Erase without rebooting.
        #[arg(long)]
        no_reboot: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Serve { device, bind } => tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?
            .block_on(serve(device, bind)),
        other => cli_run(other),
    }
}

async fn serve(device_host: String, bind: String) -> Result<()> {
    let device = Device::spawn(device_host);
    let media = Arc::new(MediaHub::new()?);
    let app = Arc::new(App::new(
        device.clone(),
        Arc::clone(&media),
        Arc::new(AtomicBool::new(false)),
    ));
    tokio::spawn(rtc::media_pump(device, Arc::clone(&media)));
    tokio::spawn(http::drive_watchdog(Arc::clone(&app)));
    tokio::spawn(http::media_watchdog(Arc::clone(&app)));
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .with_context(|| format!("bind {bind}"))?;
    eprintln!("stackchan-host listening on http://{bind}");
    axum::serve(listener, http::router(app))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

fn cli_run(command: Command) -> Result<()> {
    match command {
        Command::Wifi { action } => match action {
            WifiCommand::Show { port } => provision::show(port.as_deref()),
            WifiCommand::Set {
                ssid,
                password,
                port,
                wait_ip,
                no_reboot,
            } => provision::set(port.as_deref(), &ssid, &password, wait_ip, !no_reboot),
            WifiCommand::Clear { port, no_reboot } => provision::clear(port.as_deref(), !no_reboot),
        },
        Command::Health { url } => print_json(&format!("{url}/v1/health"), "GET", None),
        Command::Look {
            yaw,
            pitch,
            speed,
            url,
        } => print_json(
            &format!("{url}/v1/motion/look"),
            "POST",
            Some(serde_json::json!({
                "yaw_deg": yaw,
                "pitch_deg": pitch,
                "speed": speed.unwrap_or(500)
            })),
        ),
        Command::Drive {
            yaw_vel,
            pitch,
            url,
        } => print_json(
            &format!("{url}/v1/motion/drive"),
            "POST",
            Some(serde_json::json!({
                "yaw_vel": yaw_vel,
                "pitch_deg": pitch
            })),
        ),
        Command::Stop { url } => print_json(&format!("{url}/v1/motion/stop"), "POST", None),
        Command::Home { url } => print_json(&format!("{url}/v1/motion/home"), "POST", None),
        Command::Rgb { r, g, b, url } => {
            let response = ureq::put(&format!("{url}/v1/rgb"))
                .set("Content-Type", "application/json")
                .send_json(serde_json::json!({ "r": r, "g": g, "b": b }))?;
            println!("{}", response.into_string()?);
            Ok(())
        }
        Command::Snapshot { output, url } => {
            let mut reader = ureq::get(&format!("{url}/v1/camera/snapshot"))
                .call()?
                .into_reader();
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut reader, &mut bytes)?;
            match output {
                Some(path) => {
                    std::fs::write(&path, &bytes).with_context(|| path.display().to_string())?
                }
                None => std::io::Write::write_all(&mut std::io::stdout(), &bytes)?,
            }
            Ok(())
        }
        Command::Capture {
            output,
            seconds,
            url,
        } => capture_pcm(url, seconds, output),
        Command::Play {
            kind,
            hz,
            end_hz,
            seconds,
            amplitude,
            url,
        } => print_json(
            &format!("{url}/v1/audio/play"),
            "POST",
            Some(serde_json::json!({
                "kind": kind,
                "hz": hz,
                "end_hz": end_hz,
                "seconds": seconds,
                "amplitude": amplitude
            })),
        ),
        Command::Serve { .. } => unreachable!(),
    }
}

fn capture_pcm(url: String, seconds: f32, output: Option<PathBuf>) -> Result<()> {
    let seconds = seconds.clamp(0.2, 8.0);
    let mut reader = ureq::get(&format!("{url}/v1/audio/capture?seconds={seconds}"))
        .timeout(std::time::Duration::from_secs_f32(seconds + 5.0))
        .call()
        .context("capture request")?
        .into_reader();
    let mut wav = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut wav).context("capture body")?;
    if wav.get(..4) != Some(&b"RIFF"[..]) {
        anyhow::bail!(
            "expected WAV, got {}",
            String::from_utf8_lossy(&wav[..wav.len().min(200)])
        );
    }
    if let Some(path) = output {
        std::fs::write(&path, &wav).with_context(|| path.display().to_string())?;
        eprintln!("wrote {}", path.display());
    }
    let pcm = if wav.len() > 44 { &wav[44..] } else { &[] };
    let samples = crate::pcm::samples_from_le(pcm);
    let hop = crate::pcm::analyze(&samples);
    let voip = crate::pcm::opus_roundtrip(&samples, opus_pure::Application::Voip);
    let audio = crate::pcm::opus_roundtrip(&samples, opus_pure::Application::Audio);
    let mut report = serde_json::json!({ "hop": crate::pcm::stats_json(&hop) });
    match voip {
        Ok(roundtrip) => {
            report["opus_voip"] = crate::pcm::stats_json(&crate::pcm::analyze(&roundtrip));
            report["opus_voip_residual_rms"] =
                serde_json::json!(crate::pcm::residual_rms(&samples, &roundtrip));
        }
        Err(error) => report["opus_voip_error"] = serde_json::json!(error.to_string()),
    }
    match audio {
        Ok(roundtrip) => {
            report["opus_audio"] = crate::pcm::stats_json(&crate::pcm::analyze(&roundtrip));
            report["opus_audio_residual_rms"] =
                serde_json::json!(crate::pcm::residual_rms(&samples, &roundtrip));
        }
        Err(error) => report["opus_audio_error"] = serde_json::json!(error.to_string()),
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn print_json(url: &str, method: &str, body: Option<serde_json::Value>) -> Result<()> {
    let response = match (method, body) {
        ("GET", _) => ureq::get(url).call()?,
        ("POST", Some(json)) => ureq::post(url)
            .set("Content-Type", "application/json")
            .send_json(json)?,
        ("POST", None) => ureq::post(url).call()?,
        _ => unreachable!(),
    };
    println!("{}", response.into_string()?);
    Ok(())
}
