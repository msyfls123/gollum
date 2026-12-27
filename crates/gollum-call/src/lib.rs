//! CallRoom HTTP/WebSocket client, room session actor and M2 WebRTC media
//! transport.
//!
//! Protocol DTOs live in `gollum-room-protocol`; this crate handles
//! authenticated HTTP endpoints (`/api/rooms`, join, TURN credentials),
//! the `/api/rooms/:id/ws` WebSocket lifecycle, close codes, reconnect backoff,
//! and the per-peer WebRTC media session built on `gollum-media::webrtc`.

pub mod error;
pub mod http;
pub mod media;
pub mod model;
mod session;
mod ws;

pub use error::RoomError;
pub use gollum_media::webrtc::{
    CandidateType, IceConnectionState, PeerConnectionState, PeerStats, SignalingState,
};
pub use gollum_room_protocol;
pub use http::{
    DEFAULT_CALLROOM_HTTP_BASE_URL, DEFAULT_CALLROOM_WS_BASE_URL, RoomClientConfig, RoomHttpClient,
    derive_ws_base_url,
};
pub use media::{
    CallEvent, CallMediaConfig, CallMediaSession, CallSnapshot, DEFAULT_STATS_INTERVAL,
    DEFAULT_STUN_URLS, DEFAULT_VIDEO_BITRATE_BPS, MAX_PENDING_CANDIDATES, PeerCallSnapshot,
    VideoFrameSink,
};
pub use model::{
    ConnectionState, ReconnectPolicy, RemoteMediaState, RoomCommand, RoomEvent, RoomSnapshot,
};
pub use session::{RoomSession, RoomSessionConfig};
