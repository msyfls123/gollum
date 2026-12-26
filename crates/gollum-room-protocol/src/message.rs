use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model::{
    ChatMessage, CloseReason, IceCandidateInit, LeaveReason, ParticipantPresence, QualityPolicy,
    RoomSummary,
};

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("missing or invalid message `type` field")]
    MissingType,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum SignalData {
    Offer {
        sdp: String,
    },
    Answer {
        sdp: String,
    },
    IceCandidate {
        candidate: IceCandidateInit,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum ClientMessage {
    Signal {
        to: String,
        data: SignalData,
    },
    Chat {
        text: String,
    },
    MediaState {
        camera: bool,
        microphone: bool,
    },
    RelayState {
        relay: bool,
    },
    SetAdmin {
        user_id: String,
    },
    CloseRoom,
    Leave,
    Ping {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ts: Option<i64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum ServerMessage {
    RoomState {
        room: RoomSummary,
        #[serde(rename = "self")]
        self_: ParticipantPresence,
        participants: Vec<ParticipantPresence>,
        recent_messages: Vec<ChatMessage>,
    },
    ParticipantJoined {
        participant: ParticipantPresence,
    },
    ParticipantLeft {
        user_id: String,
        reason: LeaveReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_admin_user_id: Option<String>,
    },
    AdminChanged {
        admin_user_id: String,
        participants: Vec<ParticipantPresence>,
    },
    Signal {
        from: String,
        data: SignalData,
    },
    Chat {
        message: ChatMessage,
    },
    MediaState {
        from: String,
        camera: bool,
        microphone: bool,
    },
    RoomClosed {
        reason: CloseReason,
        closed_by: Option<String>,
        closed_at: String,
    },
    QualityPolicy(QualityPolicy),
    Error {
        code: String,
        message: String,
    },
    Pong {
        #[serde(default)]
        ts: Option<i64>,
    },
}

const KNOWN_SERVER_MESSAGE_TYPES: &[&str] = &[
    "room-state",
    "participant-joined",
    "participant-left",
    "admin-changed",
    "signal",
    "chat",
    "media-state",
    "room-closed",
    "quality-policy",
    "error",
    "pong",
];

impl ServerMessage {
    /// Parses a server message; unknown `type` values return `Ok(None)` so
    /// clients can ignore future message kinds without dropping the socket.
    pub fn parse_value(value: serde_json::Value) -> Result<Option<Self>, ProtocolError> {
        let Some(kind) = value.get("type").and_then(|value| value.as_str()) else {
            return Err(ProtocolError::MissingType);
        };
        if !KNOWN_SERVER_MESSAGE_TYPES.contains(&kind) {
            return Ok(None);
        }
        Ok(Some(serde_json::from_value(value)?))
    }

    pub fn parse_str(input: &str) -> Result<Option<Self>, ProtocolError> {
        let value: serde_json::Value = serde_json::from_str(input)?;
        Self::parse_value(value)
    }
}
