use thiserror::Error;

/// Errors surfaced by the CallRoom HTTP, WebSocket and session layers.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RoomError {
    #[error("Please sign in again")]
    Unauthorized,
    #[error("Room not found")]
    RoomNotFound,
    #[error("Room is closed")]
    RoomClosed,
    #[error("Room is full")]
    RoomFull,
    #[error("A room password is required")]
    PasswordRequired,
    #[error("Incorrect room password")]
    InvalidPassword,
    #[error("You have left the room")]
    Left,
    #[error("You joined this room from another window or device")]
    Replaced,
    #[error("You are not a participant of this room")]
    NotParticipant,
    #[error("Forbidden: {0}")]
    Forbidden(String),
    #[error("Invalid request: {0}")]
    BadRequest(String),
    #[error("Too many requests, please try again later")]
    RateLimited,
    #[error("Target member is not online")]
    TargetNotFound,
    #[error("Invalid message: {0}")]
    InvalidMessage(String),
    #[error("Server rejected the request ({code}): {message}")]
    ServerMessage { code: String, message: String },
    #[error("Room server error ({status}): {message}")]
    Server { status: u16, message: String },
    #[error("Invalid URL: {0}")]
    InvalidUrl(String),
    #[error("Network error: {0}")]
    Network(String),
    #[error("WebSocket error: {0}")]
    WebSocket(String),
    #[error("Connection lost: {0}")]
    ConnectionLost(String),
    #[error("Invalid JSON: {0}")]
    Json(String),
    #[error("Protocol error: {0}")]
    Protocol(String),
    #[error("Not connected to a room")]
    NotConnected,
    #[error("Room session is closed")]
    Closed,
    #[error("Invalid input: {0}")]
    InvalidInput(String),
}

impl From<reqwest::Error> for RoomError {
    fn from(error: reqwest::Error) -> Self {
        Self::Network(error.to_string())
    }
}

impl From<serde_json::Error> for RoomError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error.to_string())
    }
}

impl From<gollum_room_protocol::ProtocolError> for RoomError {
    fn from(error: gollum_room_protocol::ProtocolError) -> Self {
        Self::Protocol(error.to_string())
    }
}

impl RoomError {
    /// Maps a CallRoom error code from an HTTP error body or a WebSocket
    /// `error` message to a typed variant.
    pub fn from_code(code: &str, message: &str) -> Self {
        let message = message.to_string();
        match code {
            "UNAUTHORIZED" => Self::Unauthorized,
            "ROOM_NOT_FOUND" => Self::RoomNotFound,
            "ROOM_CLOSED" => Self::RoomClosed,
            "ROOM_FULL" => Self::RoomFull,
            "PASSWORD_REQUIRED" => Self::PasswordRequired,
            "INVALID_PASSWORD" => Self::InvalidPassword,
            "NOT_PARTICIPANT" => Self::NotParticipant,
            "FORBIDDEN" => Self::Forbidden(message),
            "BAD_REQUEST" => Self::BadRequest(message),
            "RATE_LIMITED" => Self::RateLimited,
            "TARGET_NOT_FOUND" => Self::TargetNotFound,
            "INVALID_MESSAGE" => Self::InvalidMessage(message),
            other => Self::ServerMessage {
                code: other.to_string(),
                message,
            },
        }
    }
}
