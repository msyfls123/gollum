//! GPUI-free WebRTC peer adapter built on `webrtc` 0.21.
//!
//! The adapter owns PeerConnection/Track setup, ICE server configuration,
//! offer/answer SDP helpers, local ICE candidate mapping, basic stats and
//! relay detection. It intentionally does not know about CallRoom protocol
//! DTOs, camera capture or GPUI rendering.

mod peer;
mod vp8_rtp;

use std::fmt;

pub use crate::audio::RemoteAudioPacket;
pub use peer::WebRtcPeer;

/// Payload type used for the VP8 video codec when we are the offerer.
pub const DEFAULT_VP8_PAYLOAD_TYPE: u8 = 96;

/// Payload type used for the Opus audio codec when we are the offerer.
pub const DEFAULT_OPUS_PAYLOAD_TYPE: u8 = 111;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceServerConfig {
    pub urls: Vec<String>,
    pub username: String,
    pub credential: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WebRtcConfig {
    pub ice_servers: Vec<IceServerConfig>,
    /// Forces ICE to gather only relay candidates (`iceTransportPolicy=relay`).
    pub relay_only: bool,
    pub local_udp_addrs: Vec<String>,
}

impl Default for WebRtcConfig {
    fn default() -> Self {
        Self {
            ice_servers: Vec::new(),
            relay_only: false,
            local_udp_addrs: vec!["0.0.0.0:0".to_string()],
        }
    }
}

impl WebRtcConfig {
    /// Test configuration that binds locally reachable loopback sockets.
    pub fn loopback(ice_servers: Vec<IceServerConfig>) -> Self {
        Self {
            ice_servers,
            relay_only: false,
            local_udp_addrs: vec!["127.0.0.1:0".to_string()],
        }
    }
}

/// Protocol-neutral ICE candidate fields used by the media adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceCandidateInit {
    pub candidate: String,
    pub sdp_mid: Option<String>,
    pub sdp_mline_index: Option<u16>,
    pub username_fragment: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Audio,
    Video,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PeerConnectionState {
    #[default]
    New,
    Connecting,
    Connected,
    Disconnected,
    Failed,
    Closed,
    Unknown,
}

impl fmt::Display for PeerConnectionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::New => "new",
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Disconnected => "disconnected",
            Self::Failed => "failed",
            Self::Closed => "closed",
            Self::Unknown => "unknown",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SignalingState {
    #[default]
    Stable,
    HaveLocalOffer,
    HaveRemoteOffer,
    HaveLocalPranswer,
    HaveRemotePranswer,
    Closed,
    Unknown,
}

impl fmt::Display for SignalingState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stable => "stable",
            Self::HaveLocalOffer => "have-local-offer",
            Self::HaveRemoteOffer => "have-remote-offer",
            Self::HaveLocalPranswer => "have-local-pranswer",
            Self::HaveRemotePranswer => "have-remote-pranswer",
            Self::Closed => "closed",
            Self::Unknown => "unknown",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IceConnectionState {
    #[default]
    New,
    Checking,
    Connected,
    Completed,
    Disconnected,
    Failed,
    Closed,
    Unknown,
}

impl fmt::Display for IceConnectionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::New => "new",
            Self::Checking => "checking",
            Self::Connected => "connected",
            Self::Completed => "completed",
            Self::Disconnected => "disconnected",
            Self::Failed => "failed",
            Self::Closed => "closed",
            Self::Unknown => "unknown",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IceGatheringState {
    #[default]
    New,
    Gathering,
    Complete,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WebRtcEvent {
    LocalIceCandidate(IceCandidateInit),
    SignalingState(SignalingState),
    IceConnectionState(IceConnectionState),
    IceGatheringState(IceGatheringState),
    ConnectionState(PeerConnectionState),
    RemoteTrack {
        kind: MediaKind,
        track_id: String,
        stream_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CandidateType {
    #[default]
    Unknown,
    Host,
    Srflx,
    Prflx,
    Relay,
}

/// A selected candidate pair is a relay pair when either side uses TURN.
pub fn candidate_pair_is_relay(
    local: Option<CandidateType>,
    remote: Option<CandidateType>,
) -> bool {
    matches!(local, Some(CandidateType::Relay))
        || matches!(remote, Some(CandidateType::Relay))
}

#[derive(Debug, Clone, PartialEq)]
pub struct CandidatePairStats {
    pub local_type: CandidateType,
    pub remote_type: CandidateType,
    pub relay: bool,
    pub nominated: bool,
    pub current_round_trip_time: f64,
    pub available_outgoing_bitrate: f64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
}

impl Default for CandidatePairStats {
    fn default() -> Self {
        Self {
            local_type: CandidateType::Unknown,
            remote_type: CandidateType::Unknown,
            relay: false,
            nominated: false,
            current_round_trip_time: 0.0,
            available_outgoing_bitrate: 0.0,
            bytes_sent: 0,
            bytes_received: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct OutboundVideoStats {
    pub bytes_sent: u64,
    pub packets_sent: u64,
    pub frames_encoded: u32,
    pub frames_sent: u32,
    pub frames_per_second: f64,
    pub target_bitrate: f64,
    /// True when the encoder reports bandwidth as the current quality
    /// limitation reason.
    pub quality_limitation_bandwidth: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct OutboundAudioStats {
    pub bytes_sent: u64,
    pub packets_sent: u64,
    pub target_bitrate: f64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PeerStats {
    pub selected_pair: Option<CandidatePairStats>,
    pub outbound_video: Option<OutboundVideoStats>,
    pub outbound_audio: Option<OutboundAudioStats>,
    /// Remote receiver fraction lost from the latest RTCP receiver report.
    pub remote_fraction_lost: f64,
    /// Remote receiver round-trip time in seconds from the latest RTCP report.
    pub remote_round_trip_time: f64,
    pub transport_bytes_sent: u64,
    pub transport_bytes_received: u64,
    pub relay: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_pair_detection_checks_both_sides() {
        assert!(candidate_pair_is_relay(
            Some(CandidateType::Relay),
            Some(CandidateType::Host)
        ));
        assert!(candidate_pair_is_relay(
            Some(CandidateType::Srflx),
            Some(CandidateType::Relay)
        ));
        assert!(!candidate_pair_is_relay(
            Some(CandidateType::Host),
            Some(CandidateType::Srflx)
        ));
        assert!(!candidate_pair_is_relay(None, None));
    }

    #[test]
    fn state_display_matches_webrtc_names() {
        assert_eq!(PeerConnectionState::Connected.to_string(), "connected");
        assert_eq!(SignalingState::HaveLocalOffer.to_string(), "have-local-offer");
        assert_eq!(IceConnectionState::Completed.to_string(), "completed");
    }
}
