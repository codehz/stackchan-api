//! Shared VP8/Opus tracks and per-browser PeerConnections.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use bytes::Bytes;
use tokio::sync::Mutex;
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_OPUS, MIME_TYPE_VP8};
use webrtc::api::setting_engine::SettingEngine;
use webrtc::api::APIBuilder;
use webrtc::ice::mdns::MulticastDnsMode;
use webrtc::ice::network_type::NetworkType;
use webrtc::interceptor::registry::Registry;
use webrtc::media::Sample;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtp_transceiver::rtp_codec::{RTCRtpCodecCapability, RTPCodecType};
use webrtc::rtp_transceiver::rtp_transceiver_direction::RTCRtpTransceiverDirection;
use webrtc::rtp_transceiver::RTCRtpTransceiverInit;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;

use stackchan_link::Device;

use crate::encode::{self, VideoEncoder};

pub struct MediaHub {
    pub video: Arc<TrackLocalStaticSample>,
    pub audio: Arc<TrackLocalStaticSample>,
    api: webrtc::api::API,
    peers: Arc<AtomicUsize>,
}

impl MediaHub {
    pub fn new() -> Result<Self> {
        let mut media = MediaEngine::default();
        media.register_default_codecs()?;

        let mut registry = Registry::new();
        registry = register_default_interceptors(registry, &mut media)?;

        let mut settings = SettingEngine::default();
        settings.set_ice_multicast_dns_mode(MulticastDnsMode::Disabled);
        settings.set_include_loopback_candidate(true);
        settings.set_network_types(vec![NetworkType::Udp4]);

        let api = APIBuilder::new()
            .with_media_engine(media)
            .with_interceptor_registry(registry)
            .with_setting_engine(settings)
            .build();

        let video = Arc::new(TrackLocalStaticSample::new(
            RTCRtpCodecCapability {
                mime_type: MIME_TYPE_VP8.to_owned(),
                clock_rate: 90000,
                ..Default::default()
            },
            "video".to_owned(),
            "stackchan".to_owned(),
        ));
        let audio = Arc::new(TrackLocalStaticSample::new(
            RTCRtpCodecCapability {
                mime_type: MIME_TYPE_OPUS.to_owned(),
                clock_rate: 48000,
                channels: 2,
                sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
                ..Default::default()
            },
            "audio".to_owned(),
            "stackchan".to_owned(),
        ));

        Ok(Self {
            video,
            audio,
            api,
            peers: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub fn peer_count(&self) -> usize {
        self.peers.load(Ordering::Relaxed)
    }

    pub async fn answer_offer(
        &self,
        offer_sdp: String,
        device: Device,
        ptt: Arc<AtomicBool>,
    ) -> Result<String> {
        let config = RTCConfiguration {
            ice_servers: vec![],
            ..Default::default()
        };
        let pc = self.api.new_peer_connection(config).await?;

        pc.add_track(Arc::clone(&self.video) as Arc<dyn TrackLocal + Send + Sync>)
            .await?;
        pc.add_track(Arc::clone(&self.audio) as Arc<dyn TrackLocal + Send + Sync>)
            .await?;
        pc.add_transceiver_from_kind(
            RTPCodecType::Audio,
            Some(RTCRtpTransceiverInit {
                direction: RTCRtpTransceiverDirection::Recvonly,
                send_encodings: Vec::new(),
            }),
        )
        .await?;

        let ptt_track = Arc::clone(&ptt);
        let device_track = device.clone();
        pc.on_track(Box::new(move |track, _, _| {
            let ptt = Arc::clone(&ptt_track);
            let device = device_track.clone();
            Box::pin(async move {
                let mut decoder = match encode::opus_decoder() {
                    Ok(decoder) => decoder,
                    Err(error) => {
                        eprintln!("webrtc: opus decoder: {error:#}");
                        return;
                    }
                };
                let mut pending = Vec::new();
                loop {
                    match track.read_rtp().await {
                        Ok((packet, _)) => {
                            if !ptt.load(Ordering::Relaxed) {
                                pending.clear();
                                continue;
                            }
                            match encode::decode_opus(&mut decoder, &packet.payload) {
                                Ok(samples) => {
                                    for pcm in encode::drain_pcm_frames(&mut pending, &samples) {
                                        device.send_pcm_down(pcm).await;
                                    }
                                }
                                Err(error) => eprintln!("webrtc: opus: {error:#}"),
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
        }));

        let offer = RTCSessionDescription::offer(offer_sdp)?;
        pc.set_remote_description(offer).await?;
        let answer = pc.create_answer(None).await?;
        let mut gather = pc.gathering_complete_promise().await;
        pc.set_local_description(answer).await?;
        let _ = gather.recv().await;
        let local = pc
            .local_description()
            .await
            .ok_or_else(|| anyhow!("missing local description"))?;

        self.peers.fetch_add(1, Ordering::Relaxed);
        tokio::spawn(hold_peer(pc, Arc::clone(&self.peers)));
        Ok(local.sdp)
    }
}

async fn hold_peer(pc: RTCPeerConnection, peers: Arc<AtomicUsize>) {
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if matches!(
            pc.connection_state(),
            RTCPeerConnectionState::Failed
                | RTCPeerConnectionState::Closed
                | RTCPeerConnectionState::Disconnected
        ) {
            let _ = pc.close().await;
            peers.fetch_sub(1, Ordering::Relaxed);
            break;
        }
    }
}

pub async fn media_pump(device: Device, hub: Arc<MediaHub>) {
    let mut jpeg_rx = device.subscribe_jpeg();
    let mut pcm_rx = device.subscribe_pcm();
    let encoder = Mutex::new(VideoEncoder::new());
    let mut opus = match encode::opus_encoder() {
        Ok(encoder) => encoder,
        Err(error) => {
            eprintln!("opus: {error:#}");
            return;
        }
    };

    loop {
        tokio::select! {
            changed = jpeg_rx.changed() => {
                if changed.is_err() {
                    return;
                }
                let Some(jpeg) = jpeg_rx.borrow().clone() else {
                    continue;
                };
                let encoded = {
                    let mut encoder = encoder.lock().await;
                    match encoder.encode_jpeg(&jpeg) {
                        Ok(frame) => frame,
                        Err(error) => {
                            eprintln!("vp8: {error:#}");
                            None
                        }
                    }
                };
                if let Some(frame) = encoded {
                    let _ = hub.video
                        .write_sample(&Sample {
                            data: Bytes::from(frame),
                            duration: Duration::from_millis(100),
                            ..Default::default()
                        })
                        .await;
                }
            }
            pcm = pcm_rx.recv() => {
                match pcm {
                    Ok(chunk) => {
                        match encode::encode_pcm(&mut opus, &chunk) {
                            Ok(packet) => {
                                let _ = hub.audio
                                    .write_sample(&Sample {
                                        data: Bytes::from(packet),
                                        duration: Duration::from_millis(20),
                                        ..Default::default()
                                    })
                                    .await;
                            }
                            Err(error) => eprintln!("opus: {error:#}"),
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        }
    }
}
