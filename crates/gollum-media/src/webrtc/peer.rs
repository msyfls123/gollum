use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{MIME_TYPE_OPUS, MIME_TYPE_VP8, MediaEngine};
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
    RtpCodecKind,
};
use rtc::rtp_transceiver::{RTCRtpTransceiverDirection, RTCRtpTransceiverInit};
use tokio::sync::mpsc;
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

use crate::core::{EncodedVideoFrame, MediaError};

use super::{
    CandidatePairStats, CandidateType, DEFAULT_OPUS_PAYLOAD_TYPE, DEFAULT_VP8_PAYLOAD_TYPE,
    IceCandidateInit,
    IceConnectionState, IceGatheringState, MediaKind, OutboundVideoStats,
    PeerConnectionState, PeerStats, SignalingState, WebRtcConfig, WebRtcEvent,
    candidate_pair_is_relay,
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

        // M2 does not decode remote media yet, but track events must be drained
        // so the driver's per-track event channel never backs up.
        let packets = Arc::clone(&self.remote_packets_received);
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                while let Some(event) = track.poll().await {
                    match event {
                        TrackRemoteEvent::OnRtpPacket(_) => {
                            packets.fetch_add(1, Ordering::Relaxed);
                        }
                        TrackRemoteEvent::OnEnded => break,
                        _ => {}
                    }
                }
            });
        }
    }
}

struct NegotiatedVideoSender {
    ssrc: u32,
    payload_type: u8,
}

struct LocalVideoTrack {
    track: Arc<TrackLocalStaticSample>,
    sender: Arc<dyn RtpSender>,
    ssrc: u32,
    negotiated: Option<NegotiatedVideoSender>,
}

/// A WebRTC peer connection with an optional local VP8 video track.
pub struct WebRtcPeer {
    pc: Arc<dyn PeerConnection>,
    video: Option<LocalVideoTrack>,
    remote_packets_received: Arc<AtomicU64>,
    video_frames_written: AtomicU64,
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
        let handler = Arc::new(EventHandler {
            events,
            remote_packets_received: Arc::clone(&remote_packets_received),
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
            video: None,
            remote_packets_received,
            video_frames_written: AtomicU64::new(0),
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
                    format!("gollum-stream-{ssrc}"),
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
            video.negotiated = Some(NegotiatedVideoSender {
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

    /// Returns a snapshot of the peer's selected candidate pair and outbound
    /// video stream statistics.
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
        let _ = self.pc.close().await;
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
        });

    PeerStats {
        selected_pair,
        outbound_video,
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
    use crate::core::{MediaTimestamp, PixelFormat, VideoCodec, VideoEncodingConfig, VideoFrame};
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

        // Ensure event queues don't grow unbounded in the test.
        let mut seen = VecDeque::new();
        while let Ok(event) = offer_events_rx.try_recv() {
            seen.push_back(event);
        }
        offerer.close().await;
        answerer.close().await;
    }
}
