//! CallRoom HTTP/WebSocket client and room session actor.
//!
//! M0 scope: protocol DTOs live in `gollum-room-protocol`; this crate handles
//! authenticated HTTP endpoints (`/api/rooms`, join, TURN credentials),
//! the `/api/rooms/:id/ws` WebSocket lifecycle, close codes and reconnect
//! backoff. Media transport is added in later milestones.

pub mod error;
pub mod http;
pub mod model;
mod session;
mod ws;

pub use error::RoomError;
pub use gollum_room_protocol;
pub use http::{
    DEFAULT_CALLROOM_HTTP_BASE_URL, DEFAULT_CALLROOM_WS_BASE_URL, RoomClientConfig, RoomHttpClient,
    derive_ws_base_url,
};
pub use model::{
    ConnectionState, ReconnectPolicy, RemoteMediaState, RoomCommand, RoomEvent, RoomSnapshot,
};
pub use session::{RoomSession, RoomSessionConfig};
