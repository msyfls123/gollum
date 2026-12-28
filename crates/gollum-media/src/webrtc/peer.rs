use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{MIME_TYPE_OPUS, MIME_TYPE_VP8, MediaEngine};
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::statistics::stats::RTCQualityLimitationReason;
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
    RtpCodecKind,
};
use rtc::rtp_transceiver::{RTCRtpTransceiverDirection, RTCRtpTransceiverInit};
use tokio::sync::{mpsc, watch};
use webrtc_rs::media_stream::track_local::TrackLocal;
use webrtc_rs::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc_rs::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc_rs::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
    RTCConfigurationBuilder, RTCIceCandidateInit as WebRtcIceCandidateInit, RTCIceCandidateType,
    RTCIceGatheringState, RTCIceServer, RTCIceTransportPolicy, RTCPeerConnectionIceEvent,
    RTCPeerConnectionState as WebRtcPeerConnectionState, RTCSessionDescription,
    RTCSignalingState, RTCStatsReport, RTCStatsReportEntry, Registry, StatsSelector,
};
use webrtc_rs::rtp_transceiver::RtpSender;

use crate::codec::Vp8Decoder;
use crate::core::{EncodedAudioFrame, EncodedVideoFrame, MediaError, VideoFrame};

use super::vp8_rtp::{Vp8AccessUnit, Vp8RtpAssembler};

use super::{
    CandidatePairStats, CandidateType, DEFAULT_OPUS_PAYLOAD_TYPE, DEFAULT_VP8_PAYLOAD_TYPE,
    IceCandidateInit, IceConnectionState, IceGatheringState, MediaKind, OutboundAudioStats,
    OutboundVideoStats, PeerConnectionState, PeerStats, RemoteAudioPacket, SignalingState,
    WebRtcConfig, WebRtcEvent, candidate_pair_is_relay,
};

static NEXT_SSRC: AtomicU32 = AtomicU32::new(0x1357_9BDF);

fn next_ssrc() -> u32 {
    let sequence = NEXT_SSRC.fetch_add(0x9E37_79B9, Ordering::Relaxed);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u32)
        .unwrap_or(0);
    let ssrc = time ^ sequence;
    if ssrc == 0 { 1 } else { ssrc }
}

fn vp8_codec() -> RTCRtpCodec {
    RTCRtpCodec {
        mime_type: MIME_TYPE_VP8.to_string(),
        clock_rate: 90_000,
        channels: 0,
        sdp_fmtp_line: String::new(),
        rtcp_feedback: Vec::new(),
    }
}

fn opus_codec() -> RTCRtpCodec {
    RTCRtpCodec {
        mime_type: MIME_TYPE_OPUS.to_string(),
        clock_rate: 48_000,
        channels: 2,
        sdp_fmtp_line: String::new(),
        rtcp_feedback: Vec::new(),
    }
}

fn map_webrtc_error(error: impl std::fmt::Display) -> MediaError {
    MediaError::WebRtc(error.to_string())
}

fn map_peer_connection_state(state: WebRtcPeerConnectionState) -> PeerConnectionState {
    match state {
        WebRtcPeerConnectionState::New => PeerConnectionState::New,
        WebRtcPeerConnectionState::Connecting => PeerConnectionState::Connecting,
        WebRtcPeerConnectionState::Connected => PeerConnectionState::Connected,
        WebRtcPeerConnectionState::Disconnected => PeerConnectionState::Disconnected,
        WebRtcPeerConnectionState::Failed => PeerConnectionState::Failed,
        WebRtcPeerConnectionState::Closed => PeerConnectionState::Closed,
        _ => PeerConnectionState::Unknown,
    }
}

fn map_signaling_state(state: RTCSignalingState) -> SignalingState {
    match state {
        RTCSignalingState::Stable => SignalingState::Stable,
        RTCSignalingState::HaveLocalOffer => SignalingState::HaveLocalOffer,
        RTCSignalingState::HaveRemoteOffer => SignalingState::HaveRemoteOffer,
        RTCSignalingState::HaveLocalPranswer => SignalingState::HaveLocalPranswer,
        RTCSignalingState::HaveRemotePranswer => SignalingState::HaveRemotePranswer,
        RTCSignalingState::Closed => SignalingState::Closed,
        _ => SignalingState::Unknown,
    }
}

fn map_ice_connection_state(
    state: webrtc_rs::peer_connection::RTCIceConnectionState,
) -> IceConnectionState {
    use webrtc_rs::peer_connection::RTCIceConnectionState;
    match state {
        RTCIceConnectionState::New => IceConnectionState::New,
        RTCIceConnectionState::Checking => IceConnectionState::Checking,
        RTCIceConnectionState::Connected => IceConnectionState::Connected,
        RTCIceConnectionState::Completed => IceConnectionState::Completed,
        RTCIceConnectionState::Disconnected => IceConnectionState::Disconnected,
        RTCIceConnectionState::Failed => IceConnectionState::Failed,
        RTCIceConnectionState::Closed => IceConnectionState::Closed,
        _ => IceConnectionState::Unknown,
    }
}

fn map_gathering_state(state: RTCIceGatheringState) -> IceGatheringState {
    match state {
        RTCIceGatheringState::New => IceGatheringState::New,
        RTCIceGatheringState::Gathering => IceGatheringState::Gathering,
        RTCIceGatheringState::Complete => IceGatheringState::Complete,
        _ => IceGatheringState::Unknown,
    }
}

fn map_candidate_type(candidate_type: RTCIceCandidateType) -> CandidateType {
    match candidate_type {
        RTCIceCandidateType::Host => CandidateType::Host,
        RTCIceCandidateType::Srflx => CandidateType::Srflx,
        RTCIceCandidateType::Prflx => CandidateType::Prflx,
        RTCIceCandidateType::Relay => CandidateType::Relay,
        _ => CandidateType::Unknown,
    }
}

fn local_candidate_from_json(json: WebRtcIceCandidateInit) -> Option<IceCandidateInit> {
    let candidate = json.candidate.trim();
    if candidate.is_empty() || candidate == "candidate:" {
        return None;
    }
    let sdp_mid = json
        .sdp_mid
        .map(|mid| mid.trim().to_string())
        .filter(|mid| !mid.is_empty())
        .or_else(|| Some("0".to_string()));
    Some(IceCandidateInit {
        candidate: candidate.to_string(),
        sdp_mid,
        sdp_mline_index: json.sdp_mline_index.or(Some(0)),
        username_fragment: json.username_fragment,
    })
}

struct EventHandler {
    events: mpsc::UnboundedSender<WebRtcEvent>,
    remote_packets_received: Arc<AtomicU64>,
    remote_video_tx: watch::Sender<Option<Arc<VideoFrame>>>,
    remote_audio_tx: mpsc::UnboundedSender<RemoteAudioPacket>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for EventHandler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        let Ok(json) = event.candidate.to_json() else {
            return;
        };
        let Some(candidate) = local_candidate_from_json(json) else {
            return;
        };
        let _ = self.events.send(WebRtcEvent::LocalIceCandidate(candidate));
    }

    async fn on_signaling_state_change(&self, state: RTCSignalingState) {
        let _ = self
            .events
            .send(WebRtcEvent::SignalingState(map_signaling_state(state)));
    }

    async fn on_ice_connection_state_change(
        &self,
        state: webrtc_rs::peer_connection::RTCIceConnectionState,
    ) {
        let _ = self.events.send(WebRtcEvent::IceConnectionState(
            map_ice_connection_state(state),
        ));
    }

    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        let _ = self.events.send(WebRtcEvent::IceGatheringState(
            map_gathering_state(state),
        ));
    }

    async fn on_connection_state_change(&self, state: WebRtcPeerConnectionState) {
        let _ = self
            .events
            .send(WebRtcEvent::ConnectionState(map_peer_connection_state(state)));
    }

    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        let kind = if track.kind().await == RtpCodecKind::Video {
            MediaKind::Video
        } else {
            MediaKind::Audio
        };
        let track_id = track.track_id().await;
        let stream_id = track.stream_id().await;
        let _ = self.events.send(WebRtcEvent::RemoteTrack {
            kind,
            track_id,
            stream_id,
        });

        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        match kind {
            MediaKind::Video => self.spawn_video_track(track),
            MediaKind::Audio => {
                // Opus RTP packets carry one Opus packet per payload; forward
                // them to the session-level jitter buffer/decoder without
                // blocking the WebRTC driver.
                let packets = Arc::clone(&self.remote_packets_received);
                let audio_tx = self.remote_audio_tx.clone();
                tokio::spawn(async move {
                    while let Some(event) = track.poll().await {
                        match event {
                            TrackRemoteEvent::OnRtpPacket(packet) => {
                                packets.fetch_add(1, Ordering::Relaxed);
                                let packet = RemoteAudioPacket::new(
                                    packet.header.sequence_number,
                                    packet.header.timestamp,
                                    packet.payload.to_vec(),
                                );
                                if audio_tx.send(packet).is_err() {
                                    break;
                                }
                            }
                            TrackRemoteEvent::OnEnded => break,
                            _ => {}
                        }
                    }
                });
            }
        }
    }
}

impl EventHandler {
    /// Drains a remote VP8 video track on a Tokio task, depacketizes RTP into
    /// VP8 access units and decodes them on a dedicated worker thread. The
    /// latest decoded frame is published through a `watch` channel so a slow
    /// consumer coalesces to the newest frame instead of accumulating lag.
    fn spawn_video_track(&self, track: Arc<dyn TrackRemote>) {
        let (raw_tx, raw_rx) = std::sync::mpsc::channel::<Vp8AccessUnit>();
        let (pli_tx, mut pli_rx) = mpsc::unbounded_channel::<()>();
        let remote_ssrc = Arc::new(AtomicU32::new(0));
        let decoder_video_tx = self.remote_video_tx.clone();
        let decoder_pli_tx = pli_tx.clone();

        let _ = std::thread::Builder::new()
            .name("gollum-vp8-decode".to_string())
            .spawn(move || {
                let mut decoder = Vp8Decoder::new();
                let mut last_pli: Option<Instant> = None;
                while let Ok(unit) = raw_rx.recv() {
                    match decoder.decode(&unit.data, unit.timestamp) {
                        Ok(Some(frame)) => {
                            let _ = decoder_video_tx.send_replace(Some(Arc::new(frame)));
                        }
                        Ok(None) => {}
                        Err(_) => {
                            let now = Instant::now();
                            if last_pli.is_none_or(|last| {
                                now.duration_since(last) >= Duration::from_millis(500)
                            }) {
                                last_pli = Some(now);
                                let _ = decoder_pli_tx.send(());
                            }
                        }
                    }
                }
            });

        let pli_ssrc = Arc::clone(&remote_ssrc);
        let pli_track = Arc::clone(&track);
        let _ = tokio::spawn(async move {
            while pli_rx.recv().await.is_some() {
                let pli: Box<dyn rtc::rtcp::Packet> = Box::new(PictureLossIndication {
                    sender_ssrc: 1,
                    media_ssrc: pli_ssrc.load(Ordering::Relaxed),
                });
                if pli_track.write_rtcp(vec![pli]).await.is_err() {
                    break;
                }
            }
        });

        let remote_packets = Arc::clone(&self.remote_packets_received);
        let track_video_tx = self.remote_video_tx.clone();
        let _ = tokio::spawn(async move {
            let mut assembler = Vp8RtpAssembler::new();
            let mut initial_pli_sent = false;
            while let Some(event) = track.poll().await {
                match event {
                    TrackRemoteEvent::OnRtpPacket(packet) => {
                        remote_packets.fetch_add(1, Ordering::Relaxed);
                        remote_ssrc.store(packet.header.ssrc, Ordering::Relaxed);
                        if !initial_pli_sent {
                            initial_pli_sent = true;
                            let _ = pli_tx.send(());
                        }
                        if let Some(unit) = assembler.push_packet(&packet)
                            && raw_tx.send(unit).is_err()
                        {
                            break;
                        }
                        if assembler.take_needs_keyframe() {
                            let _ = pli_tx.send(());
                        }
                    }
                    TrackRemoteEvent::OnEnded => break,
                    _ => {}
                }
            }
            drop(raw_tx);
            let _ = track_video_tx.send_replace(None);
        });
    }
}

struct NegotiatedMediaSender {
    ssrc: u32,
    payload_type: u8,
}

struct LocalVideoTrack {
    track: Arc<TrackLocalStaticSample>,
    sender: Arc<dyn RtpSender>,
    ssrc: u32,
    negotiated: Option<NegotiatedMediaSender>,
}

struct LocalAudioTrack {
    track: Arc<TrackLocalStaticSample>,
    sender: Arc<dyn RtpSender>,
    ssrc: u32,
    negotiated: Option<NegotiatedMediaSender>,
}

/// A WebRTC peer connection with local video/audio tracks and remote media
/// reception.
pub struct WebRtcPeer {
    pc: Arc<dyn PeerConnection>,
    stream_id: String,
    video: Option<LocalVideoTrack>,
    audio: Option<LocalAudioTrack>,
    remote_packets_received: Arc<AtomicU64>,
    remote_video_tx: watch::Sender<Option<Arc<VideoFrame>>>,
    remote_video_rx: watch::Receiver<Option<Arc<VideoFrame>>>,
    remote_audio_rx: Option<mpsc::UnboundedReceiver<RemoteAudioPacket>>,
    video_frames_written: AtomicU64,
    audio_frames_written: AtomicU64,
}

impl WebRtcPeer {
    pub async fn connect(
        config: WebRtcConfig,
        events: mpsc::UnboundedSender<WebRtcEvent>,
    ) -> Result<Self, MediaError> {
        let mut media_engine = MediaEngine::default();
        media_engine
            .register_codec(
                RTCRtpCodecParameters {
                    rtp_codec: vp8_codec(),
                    payload_type: DEFAULT_VP8_PAYLOAD_TYPE,
                },
                RtpCodecKind::Video,
            )
            .map_err(map_webrtc_error)?;
        media_engine
            .register_codec(
                RTCRtpCodecParameters {
                    rtp_codec: opus_codec(),
                    payload_type: DEFAULT_OPUS_PAYLOAD_TYPE,
                },
                RtpCodecKind::Audio,
            )
            .map_err(map_webrtc_error)?;
        let registry = register_default_interceptors(Registry::new(), &mut media_engine)
            .map_err(map_webrtc_error)?;

        let ice_servers = config
            .ice_servers
            .iter()
            .map(|server| RTCIceServer {
                urls: server.urls.clone(),
                username: server.username.clone(),
                credential: server.credential.clone(),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let mut config_builder = RTCConfigurationBuilder::new().with_ice_servers(ice_servers);
        if config.relay_only {
            config_builder = config_builder.with_ice_transport_policy(RTCIceTransportPolicy::Relay);
        }
        let rtc_config = config_builder.build();

        let remote_packets_received = Arc::new(AtomicU64::new(0));
        let (remote_video_tx, remote_video_rx) = watch::channel(None);
        let (remote_audio_tx, remote_audio_rx) = mpsc::unbounded_channel();
        let handler = Arc::new(EventHandler {
            events,
            remote_packets_received: Arc::clone(&remote_packets_received),
            remote_video_tx: remote_video_tx.clone(),
            remote_audio_tx,
        });

        let udp_addrs = if config.local_udp_addrs.is_empty() {
            vec!["0.0.0.0:0".to_string()]
        } else {
            config.local_udp_addrs
        };
        let pc = PeerConnectionBuilder::new()
            .with_configuration(rtc_config)
            .with_media_engine(media_engine)
            .with_interceptor_registry(registry)
            .with_handler(handler)
            .with_udp_addrs(udp_addrs)
            .build()
            .await
            .map_err(map_webrtc_error)?;

        Ok(Self {
            pc: Arc::new(pc),
            stream_id: format!("gollum-stream-{}", next_ssrc()),
            video: None,
            audio: None,
            remote_packets_received,
            remote_video_tx,
            remote_video_rx,
            remote_audio_rx: Some(remote_audio_rx),
            video_frames_written: AtomicU64::new(0),
            audio_frames_written: AtomicU64::new(0),
        })
    }

    /// Registers the single local VP8 video track. Calling this twice is a no-op.
    pub async fn add_video_track(&mut self) -> Result<(), MediaError> {
        if self.video.is_some() {
            return Ok(());
        }
        let ssrc = next_ssrc();
        let track = Arc::new(
            TrackLocalStaticSample::new(
                Instant::now(),
                MediaStreamTrack::new(
                    self.stream_id.clone(),
                    format!("gollum-video-{ssrc}"),
                    "gollum-video".to_string(),
                    RtpCodecKind::Video,
                    vec![RTCRtpEncodingParameters {
                        rtp_coding_parameters: RTCRtpCodingParameters {
                            ssrc: Some(ssrc),
                            ..Default::default()
                        },
                        codec: vp8_codec(),
                        ..Default::default()
                    }],
                ),
            )
            .map_err(map_webrtc_error)?,
        );
        let sender = self
            .pc
            .add_track(Arc::clone(&track) as Arc<dyn TrackLocal>)
            .await
            .map_err(map_webrtc_error)?;
        self.video = Some(LocalVideoTrack {
            track,
            sender,
            ssrc,
            negotiated: None,
        });
        Ok(())
    }

    pub fn has_video_track(&self) -> bool {
        self.video.is_some()
    }

    /// Updates the local video sender's maximum encoding bitrate. This is a
    /// no-op when no local video track is registered.
    pub async fn set_video_max_bitrate(&mut self, bitrate_bps: u32) -> Result<(), MediaError> {
        let Some(video) = self.video.as_ref() else {
            return Ok(());
        };
        let mut parameters = video
            .sender
            .get_parameters()
            .await
            .map_err(map_webrtc_error)?;
        if let Some(encoding) = parameters.encodings.first_mut() {
            encoding.max_bitrate = bitrate_bps;
        }
        video
            .sender
            .set_parameters(parameters, None)
            .await
            .map_err(map_webrtc_error)
    }

    /// Registers the single local Opus audio track. Calling this twice is a no-op.
    pub async fn add_audio_track(&mut self) -> Result<(), MediaError> {
        if self.audio.is_some() {
            return Ok(());
        }
        let ssrc = next_ssrc();
        let track = Arc::new(
            TrackLocalStaticSample::new(
                Instant::now(),
                MediaStreamTrack::new(
                    self.stream_id.clone(),
                    format!("gollum-audio-{ssrc}"),
                    "gollum-audio".to_string(),
                    RtpCodecKind::Audio,
                    vec![RTCRtpEncodingParameters {
                        rtp_coding_parameters: RTCRtpCodingParameters {
                            ssrc: Some(ssrc),
                            ..Default::default()
                        },
                        codec: opus_codec(),
                        ..Default::default()
                    }],
                ),
            )
            .map_err(map_webrtc_error)?,
        );
        let sender = self
            .pc
            .add_track(Arc::clone(&track) as Arc<dyn TrackLocal>)
            .await
            .map_err(map_webrtc_error)?;
        self.audio = Some(LocalAudioTrack {
            track,
            sender,
            ssrc,
            negotiated: None,
        });
        Ok(())
    }

    pub fn has_audio_track(&self) -> bool {
        self.audio.is_some()
    }

    /// Returns the receiver for encoded remote audio packets. Only one
    /// consumer is allowed; subsequent calls return `None`.
    pub fn take_remote_audio(&mut self) -> Option<mpsc::UnboundedReceiver<RemoteAudioPacket>> {
        self.remote_audio_rx.take()
    }

    /// Adds a receive-only transceiver so the peer can negotiate remote media
    /// even when no local track of that kind exists.
    pub async fn add_recvonly_transceiver(&self, kind: MediaKind) -> Result<(), MediaError> {
        let kind = match kind {
            MediaKind::Audio => RtpCodecKind::Audio,
            MediaKind::Video => RtpCodecKind::Video,
        };
        self.pc
            .add_transceiver_from_kind(
                kind,
                Some(RTCRtpTransceiverInit {
                    direction: RTCRtpTransceiverDirection::Recvonly,
                    ..Default::default()
                }),
            )
            .await
            .map(|_| ())
            .map_err(map_webrtc_error)
    }

    /// Creates an offer, applies it as the local description and returns its SDP.
    pub async fn create_offer(&self) -> Result<String, MediaError> {
        let offer = self
            .pc
            .create_offer(None)
            .await
            .map_err(map_webrtc_error)?;
        let sdp = offer.sdp.clone();
        self.pc
            .set_local_description(offer)
            .await
            .map_err(map_webrtc_error)?;
        Ok(sdp)
    }

    /// Creates an answer to the current remote offer, applies it locally and
    /// returns its SDP.
    pub async fn create_answer(&self) -> Result<String, MediaError> {
        let answer = self
            .pc
            .create_answer(None)
            .await
            .map_err(map_webrtc_error)?;
        let sdp = answer.sdp.clone();
        self.pc
            .set_local_description(answer)
            .await
            .map_err(map_webrtc_error)?;
        Ok(sdp)
    }

    pub async fn set_remote_offer(&self, sdp: String) -> Result<(), MediaError> {
        let desc = RTCSessionDescription::offer(sdp).map_err(map_webrtc_error)?;
        self.pc
            .set_remote_description(desc)
            .await
            .map_err(map_webrtc_error)
    }

    pub async fn set_remote_answer(&self, sdp: String) -> Result<(), MediaError> {
        let desc = RTCSessionDescription::answer(sdp).map_err(map_webrtc_error)?;
        self.pc
            .set_remote_description(desc)
            .await
            .map_err(map_webrtc_error)
    }

    pub async fn rollback_local_offer(&self) -> Result<(), MediaError> {
        let rollback =
            RTCSessionDescription::rollback(None).map_err(map_webrtc_error)?;
        self.pc
            .set_local_description(rollback)
            .await
            .map_err(map_webrtc_error)
    }

    pub async fn add_ice_candidate(
        &self,
        candidate: IceCandidateInit,
    ) -> Result<(), MediaError> {
        let init = WebRtcIceCandidateInit {
            candidate: candidate.candidate,
            sdp_mid: candidate.sdp_mid,
            sdp_mline_index: candidate.sdp_mline_index,
            username_fragment: candidate.username_fragment,
            url: None,
        };
        self.pc
            .add_ice_candidate(init)
            .await
            .map_err(map_webrtc_error)
    }

    pub async fn restart_ice(&self) -> Result<(), MediaError> {
        self.pc.restart_ice().await.map_err(map_webrtc_error)
    }

    /// Writes one encoded VP8 access unit to the local track. Returns `false`
    /// when no local track or negotiated VP8 codec is available yet.
    pub async fn write_video_frame(
        &mut self,
        frame: &EncodedVideoFrame,
        duration: Duration,
    ) -> Result<bool, MediaError> {
        if duration.is_zero() {
            return Err(MediaError::InvalidFormat(
                "sample duration must be non-zero",
            ));
        }
        let Some(video) = self.video.as_mut() else {
            return Ok(false);
        };
        if video.negotiated.is_none() {
            let parameters = video
                .sender
                .get_parameters()
                .await
                .map_err(map_webrtc_error)?;
            let Some(codec) = parameters
                .rtp_parameters
                .codecs
                .iter()
                .find(|codec| codec.rtp_codec.mime_type.eq_ignore_ascii_case(MIME_TYPE_VP8))
                .or_else(|| parameters.rtp_parameters.codecs.first())
            else {
                return Ok(false);
            };
            video.negotiated = Some(NegotiatedMediaSender {
                ssrc: video.ssrc,
                payload_type: codec.payload_type,
            });
        }
        let negotiated = video
            .negotiated
            .as_ref()
            .expect("negotiated video sender");
        video
            .track
            .sample_writer(negotiated.ssrc, negotiated.payload_type)
            .write_sample(&Sample {
                data: Bytes::copy_from_slice(frame.data.as_ref()),
                duration,
                ..Sample::new(Instant::now())
            })
            .await
            .map_err(map_webrtc_error)?;
        self.video_frames_written.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    /// Writes one encoded Opus packet to the local audio track. Returns
    /// `false` when no local audio track or negotiated Opus codec is
    /// available yet.
    pub async fn write_audio_frame(
        &mut self,
        frame: &EncodedAudioFrame,
    ) -> Result<bool, MediaError> {
        if frame.duration.is_zero() {
            return Err(MediaError::InvalidFormat(
                "sample duration must be non-zero",
            ));
        }
        let Some(audio) = self.audio.as_mut() else {
            return Ok(false);
        };
        if audio.negotiated.is_none() {
            let parameters = audio
                .sender
                .get_parameters()
                .await
                .map_err(map_webrtc_error)?;
            let Some(codec) = parameters
                .rtp_parameters
                .codecs
                .iter()
                .find(|codec| codec.rtp_codec.mime_type.eq_ignore_ascii_case(MIME_TYPE_OPUS))
                .or_else(|| parameters.rtp_parameters.codecs.first())
            else {
                return Ok(false);
            };
            audio.negotiated = Some(NegotiatedMediaSender {
                ssrc: audio.ssrc,
                payload_type: codec.payload_type,
            });
        }
        let negotiated = audio
            .negotiated
            .as_ref()
            .expect("negotiated audio sender");
        audio
            .track
            .sample_writer(negotiated.ssrc, negotiated.payload_type)
            .write_sample(&Sample {
                data: Bytes::copy_from_slice(frame.data.as_ref()),
                duration: frame.duration,
                ..Sample::new(Instant::now())
            })
            .await
            .map_err(map_webrtc_error)?;
        self.audio_frames_written.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    /// Returns a snapshot of the peer's selected candidate pair and outbound
    /// stream statistics.
    pub async fn stats(&self) -> Result<PeerStats, MediaError> {
        let report = self.pc.get_stats(Instant::now(), StatsSelector::None).await;
        let mut stats = stats_from_report(&report);
        // `webrtc` 0.21 does not feed frame counters from the track writer, so
        // report the frames we have actually encoded and written locally.
        let written = self.video_frames_written.load(Ordering::Relaxed) as u32;
        if let Some(video) = stats.outbound_video.as_mut() {
            video.frames_encoded = video.frames_encoded.max(written);
            video.frames_sent = video.frames_sent.max(written);
        }
        Ok(stats)
    }

    pub async fn close(&self) {
        let _ = self.remote_video_tx.send_replace(None);
        let _ = self.pc.close().await;
    }

    /// Latest decoded remote video frame, if the remote side is sending VP8
    /// video. The receiver uses latest-frame semantics: slow consumers observe
    /// the newest frame instead of queuing every frame.
    pub fn subscribe_remote_video(&self) -> watch::Receiver<Option<Arc<VideoFrame>>> {
        self.remote_video_rx.clone()
    }

    /// Number of remote RTP packets drained from remote tracks so far.
    pub fn remote_packets_received(&self) -> u64 {
        self.remote_packets_received.load(Ordering::Relaxed)
    }
}

fn stats_from_report(report: &RTCStatsReport) -> PeerStats {
    let transport = report.transport();
    let mut selected_pair = transport.and_then(|transport| {
        if transport.selected_candidate_pair_id.is_empty() {
            return None;
        }
        report
            .candidate_pairs()
            .find(|pair| pair.stats.id == transport.selected_candidate_pair_id)
    });
    if selected_pair.is_none() {
        selected_pair = report.candidate_pairs().find(|pair| pair.nominated);
    }

    let selected_pair = selected_pair.map(|pair| {
        let local_type = stats_candidate_type(report, &pair.local_candidate_id);
        let remote_type = stats_candidate_type(report, &pair.remote_candidate_id);
        CandidatePairStats {
            local_type: local_type.unwrap_or(CandidateType::Unknown),
            remote_type: remote_type.unwrap_or(CandidateType::Unknown),
            relay: candidate_pair_is_relay(local_type, remote_type),
            nominated: pair.nominated,
            current_round_trip_time: pair.current_round_trip_time,
            available_outgoing_bitrate: pair.available_outgoing_bitrate,
            bytes_sent: pair.bytes_sent,
            bytes_received: pair.bytes_received,
        }
    });
    let relay = selected_pair
        .as_ref()
        .is_some_and(|pair| pair.relay);

    let outbound_video = report
        .outbound_rtp_streams()
        .find(|stream| stream.sent_rtp_stream_stats.rtp_stream_stats.kind == RtpCodecKind::Video)
        .map(|stream| OutboundVideoStats {
            bytes_sent: stream.sent_rtp_stream_stats.bytes_sent,
            packets_sent: stream.sent_rtp_stream_stats.packets_sent,
            frames_encoded: stream.frames_encoded,
            frames_sent: stream.frames_sent,
            frames_per_second: stream.frames_per_second,
            target_bitrate: stream.target_bitrate,
            quality_limitation_bandwidth: stream.quality_limitation_reason
                == RTCQualityLimitationReason::Bandwidth,
        });
    let outbound_audio = report
        .outbound_rtp_streams()
        .find(|stream| stream.sent_rtp_stream_stats.rtp_stream_stats.kind == RtpCodecKind::Audio)
        .map(|stream| OutboundAudioStats {
            bytes_sent: stream.sent_rtp_stream_stats.bytes_sent,
            packets_sent: stream.sent_rtp_stream_stats.packets_sent,
            target_bitrate: stream.target_bitrate,
        });
    let mut remote_fraction_lost = 0.0_f64;
    let mut remote_round_trip_time = 0.0_f64;
    for entry in report.iter() {
        if let RTCStatsReportEntry::RemoteInboundRtp(remote) = entry {
            remote_fraction_lost = remote_fraction_lost.max(remote.fraction_lost);
            remote_round_trip_time = remote_round_trip_time.max(remote.round_trip_time);
        }
    }

    PeerStats {
        selected_pair,
        outbound_video,
        outbound_audio,
        remote_fraction_lost,
        remote_round_trip_time,
        transport_bytes_sent: transport.map(|transport| transport.bytes_sent).unwrap_or(0),
        transport_bytes_received: transport
            .map(|transport| transport.bytes_received)
            .unwrap_or(0),
        relay,
    }
}

fn stats_candidate_type(report: &RTCStatsReport, id: &str) -> Option<CandidateType> {
    match report.get(id)? {
        RTCStatsReportEntry::LocalCandidate(candidate) => {
            Some(map_candidate_type(candidate.candidate_type))
        }
        RTCStatsReportEntry::RemoteCandidate(candidate) => {
            Some(map_candidate_type(candidate.candidate_type))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Vp8Encoder;
    use crate::codec::{OpusAudioDecoder, OpusAudioEncoder};
    use crate::core::{
        AudioFrame, MediaTimestamp, PixelFormat, VideoCodec, VideoEncodingConfig, VideoFrame,
    };
    use std::collections::VecDeque;

    fn video_frame(width: u32, height: u32, value: u8) -> VideoFrame {
        VideoFrame {
            data: Arc::from(vec![value; (width * height * 4) as usize]),
            width,
            height,
            format: PixelFormat::Bgra32,
            timestamp: MediaTimestamp::new(0, 1, 30),
        }
    }

    #[test]
    fn local_candidate_normalizes_missing_sdp_fields() {
        let candidate = local_candidate_from_json(WebRtcIceCandidateInit {
            candidate: "candidate:1 1 UDP 1 127.0.0.1 5000 typ host".to_string(),
            sdp_mid: Some(String::new()),
            sdp_mline_index: Some(0),
            username_fragment: None,
            url: None,
        })
        .expect("candidate");
        assert_eq!(candidate.sdp_mid.as_deref(), Some("0"));
        assert_eq!(candidate.sdp_mline_index, Some(0));

        assert!(local_candidate_from_json(WebRtcIceCandidateInit {
            candidate: String::new(),
            ..Default::default()
        })
        .is_none());
    }

    async fn drain_candidates(
        events: &mut mpsc::UnboundedReceiver<WebRtcEvent>,
        peer: &WebRtcPeer,
    ) {
        while let Ok(event) = events.try_recv() {
            if let WebRtcEvent::LocalIceCandidate(candidate) = event {
                let _ = peer.add_ice_candidate(candidate).await;
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loopback_peers_negotiate_and_send_vp8_rtp() {
        let (offer_events_tx, mut offer_events_rx) = mpsc::unbounded_channel();
        let (answer_events_tx, mut answer_events_rx) = mpsc::unbounded_channel();
        let mut offerer = WebRtcPeer::connect(WebRtcConfig::loopback(Vec::new()), offer_events_tx)
            .await
            .expect("offerer");
        let mut answerer =
            WebRtcPeer::connect(WebRtcConfig::loopback(Vec::new()), answer_events_tx)
                .await
                .expect("answerer");
        let answer_remote_video = answerer.subscribe_remote_video();
        offerer.add_video_track().await.expect("offerer track");
        offerer
            .add_recvonly_transceiver(MediaKind::Audio)
            .await
            .expect("offerer audio transceiver");

        let offer_sdp = offerer.create_offer().await.expect("offer");
        assert!(offer_sdp.contains("m=video"), "offer should include video");
        assert!(offer_sdp.contains("m=audio"), "offer should include audio");
        answerer
            .set_remote_offer(offer_sdp)
            .await
            .expect("remote offer");
        // Mirror the browser/Rust answerer order: apply the remote offer first,
        // then attach the local track to the offered video transceiver.
        answerer.add_video_track().await.expect("answerer track");
        let answer_sdp = answerer.create_answer().await.expect("answer");
        offerer
            .set_remote_answer(answer_sdp)
            .await
            .expect("remote answer");

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            drain_candidates(&mut offer_events_rx, &answerer).await;
            drain_candidates(&mut answer_events_rx, &offerer).await;
            let offer_stats = offerer.stats().await.expect("offer stats");
            let answer_stats = answerer.stats().await.expect("answer stats");
            let connected = offer_stats.selected_pair.is_some()
                && answer_stats.selected_pair.is_some();
            if connected {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for loopback ICE connection"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let mut encoder = Vp8Encoder::new(VideoEncodingConfig {
            codec: VideoCodec::Vp8,
            width: 64,
            height: 64,
            fps: 30,
            bitrate_bps: 300_000,
        })
        .expect("encoder");
        let frame = video_frame(64, 64, 128);
        let mut sent_frames = 0;
        while sent_frames < 5 {
            if let Some(encoded) = encoder.encode(&frame).expect("encode") {
                let wrote = offerer
                    .write_video_frame(&encoded, Duration::from_millis(33))
                    .await
                    .expect("write frame");
                if wrote {
                    sent_frames += 1;
                }
            }
            drain_candidates(&mut offer_events_rx, &answerer).await;
            drain_candidates(&mut answer_events_rx, &offerer).await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            drain_candidates(&mut offer_events_rx, &answerer).await;
            drain_candidates(&mut answer_events_rx, &offerer).await;
            let offer_stats = offerer.stats().await.expect("offer stats");
            let answer_packets = answerer.remote_packets_received();
            if offer_stats
                .outbound_video
                .as_ref()
                .is_some_and(|video| video.bytes_sent > 0 && video.frames_encoded > 0)
                && answer_packets > 0
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for RTP delivery: offer={offer_stats:?} answer_packets={answer_packets}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let offer_stats = offerer.stats().await.expect("offer stats");
        assert!(!offer_stats.relay);
        assert_eq!(
            offer_stats.selected_pair.as_ref().map(|pair| pair.local_type),
            Some(CandidateType::Host)
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        let decoded = loop {
            if let Some(frame) = answer_remote_video.borrow().clone() {
                break frame;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for decoded remote VP8 frame"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!((decoded.width, decoded.height), (64, 64));
        assert_eq!(decoded.format, PixelFormat::Bgra32);
        assert_eq!(decoded.data.len(), 64 * 64 * 4);
        let pixel = &decoded.data[..4];
        assert!((i32::from(pixel[0]) - 128).abs() <= 24);
        assert!((i32::from(pixel[1]) - 128).abs() <= 24);
        assert!((i32::from(pixel[2]) - 128).abs() <= 24);

        // Ensure event queues don't grow unbounded in the test.
        let mut seen = VecDeque::new();
        while let Ok(event) = offer_events_rx.try_recv() {
            seen.push_back(event);
        }
        offerer.close().await;
        answerer.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn offer_uses_one_media_stream_for_video_and_audio() {
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let mut peer = WebRtcPeer::connect(WebRtcConfig::loopback(Vec::new()), events_tx)
            .await
            .expect("peer");
        peer.add_video_track().await.expect("video track");
        peer.add_audio_track().await.expect("audio track");
        let offer = peer.create_offer().await.expect("offer");
        let msids: Vec<&str> = offer
            .lines()
            .filter_map(|line| line.strip_prefix("a=msid:"))
            .collect();
        assert_eq!(msids.len(), 2, "expected video and audio msid lines: {offer}");
        let video_stream = msids
            .iter()
            .find(|line| line.contains("gollum-video-"))
            .and_then(|line| line.split_whitespace().next())
            .expect("video msid stream id");
        let audio_stream = msids
            .iter()
            .find(|line| line.contains("gollum-audio-"))
            .and_then(|line| line.split_whitespace().next())
            .expect("audio msid stream id");
        assert_eq!(
            video_stream, audio_stream,
            "video and audio tracks must share one MediaStream id: {offer}"
        );
        peer.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loopback_peers_exchange_opus_audio() {
        let (offer_events_tx, mut offer_events_rx) = mpsc::unbounded_channel();
        let (answer_events_tx, mut answer_events_rx) = mpsc::unbounded_channel();
        let mut offerer = WebRtcPeer::connect(WebRtcConfig::loopback(Vec::new()), offer_events_tx)
            .await
            .expect("offerer");
        let mut answerer =
            WebRtcPeer::connect(WebRtcConfig::loopback(Vec::new()), answer_events_tx)
                .await
                .expect("answerer");
        let mut offer_audio_rx = offerer.take_remote_audio().expect("offer audio receiver");
        let mut answer_audio_rx = answerer.take_remote_audio().expect("answer audio receiver");

        offerer.add_audio_track().await.expect("offerer audio track");
        let offer_sdp = offerer.create_offer().await.expect("offer");
        assert!(offer_sdp.contains("m=audio"), "offer should include audio");
        assert!(offer_sdp.contains("opus"), "offer should include Opus");
        answerer
            .set_remote_offer(offer_sdp)
            .await
            .expect("remote offer");
        answerer.add_audio_track().await.expect("answerer audio track");
        let answer_sdp = answerer.create_answer().await.expect("answer");
        offerer
            .set_remote_answer(answer_sdp)
            .await
            .expect("remote answer");

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            drain_candidates(&mut offer_events_rx, &answerer).await;
            drain_candidates(&mut answer_events_rx, &offerer).await;
            let offer_stats = offerer.stats().await.expect("offer stats");
            let answer_stats = answerer.stats().await.expect("answer stats");
            if offer_stats.selected_pair.is_some() && answer_stats.selected_pair.is_some() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for loopback ICE connection"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let mut encoder = OpusAudioEncoder::new(32_000).expect("opus encoder");
        let mut decoder = OpusAudioDecoder::new().expect("opus decoder");
        let mut pcm = Vec::with_capacity(960 * 2);
        for index in 0..960 {
            let sample =
                0.4 * (2.0 * std::f32::consts::PI * 440.0 * index as f32 / 48_000.0).sin();
            pcm.push(sample);
            pcm.push(sample);
        }
        let frame = AudioFrame::stereo_48k(pcm);
        let encoded = encoder.encode(&frame).expect("encode audio");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut decoded_frames = Vec::new();
        let mut offer_decoded_frames = Vec::new();
        let mut offer_sent_frames = 0;
        let mut answer_sent_frames = 0;
        while Instant::now() < deadline {
            if offerer.write_audio_frame(&encoded).await.expect("offer write") {
                offer_sent_frames += 1;
            }
            if answerer
                .write_audio_frame(&encoded)
                .await
                .expect("answer write")
            {
                answer_sent_frames += 1;
            }
            drain_candidates(&mut offer_events_rx, &answerer).await;
            drain_candidates(&mut answer_events_rx, &offerer).await;
            while let Ok(packet) = answer_audio_rx.try_recv() {
                decoded_frames.push(
                    decoder
                        .decode(&packet.payload)
                        .expect("decode remote audio"),
                );
            }
            while let Ok(packet) = offer_audio_rx.try_recv() {
                offer_decoded_frames.push(
                    decoder
                        .decode(&packet.payload)
                        .expect("decode remote audio"),
                );
            }
            if offer_sent_frames > 0
                && answer_sent_frames > 0
                && decoded_frames.len() >= 3
                && offer_decoded_frames.len() >= 3
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            decoded_frames
                .iter()
                .any(|frame| frame.rms() > 0.01 && frame.data.len() == 960 * 2),
            "expected decoded remote Opus frames: decoded={} sent={}",
            decoded_frames.len(),
            offer_sent_frames,
        );
        assert!(
            offer_decoded_frames
                .iter()
                .any(|frame| frame.rms() > 0.01 && frame.data.len() == 960 * 2),
            "expected answerer audio at offerer: decoded={} answer_sent={} offer_sent={}",
            offer_decoded_frames.len(),
            answer_sent_frames,
            offer_sent_frames,
        );
        let offer_stats = offerer.stats().await.expect("offer stats");
        assert!(
            offer_stats
                .outbound_audio
                .as_ref()
                .is_some_and(|audio| audio.packets_sent > 0),
            "offerer should report outbound audio stats: {offer_stats:?}"
        );

        offerer.close().await;
        answerer.close().await;
    }

    #[tokio::test]
    async fn video_sender_max_bitrate_updates_parameters() {
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let mut peer = WebRtcPeer::connect(WebRtcConfig::loopback(Vec::new()), events_tx)
            .await
            .expect("peer");
        peer.add_video_track().await.expect("video track");
        peer.set_video_max_bitrate(321_000)
            .await
            .expect("set max bitrate");
        let parameters = peer
            .video
            .as_ref()
            .expect("video")
            .sender
            .get_parameters()
            .await
            .expect("parameters");
        assert_eq!(parameters.encodings[0].max_bitrate, 321_000);
        peer.close().await;
    }
}
