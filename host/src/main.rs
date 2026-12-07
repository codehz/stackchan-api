//! Linux relay: TCP/UDP to the device, HTTP + WebRTC to browsers/CLI.

mod device;
mod encode;
mod http;
mod rtc;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tokio::sync::Mutex;

use crate::device::Device;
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
    Spin {
        yaw_vel: i16,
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
    let app = Arc::new(App {
        device: device.clone(),
        media: Arc::clone(&media),
        ptt: Arc::new(AtomicBool::new(false)),
        last_spin: Mutex::new(None),
    });
    tokio::spawn(rtc::media_pump(device, Arc::clone(&media)));
    tokio::spawn(http::spin_watchdog(Arc::clone(&app)));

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
        Command::Spin { yaw_vel, url } => print_json(
            &format!("{url}/v1/motion/spin"),
            "POST",
            Some(serde_json::json!({ "yaw_vel": yaw_vel })),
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
        Command::Serve { .. } => unreachable!(),
    }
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
