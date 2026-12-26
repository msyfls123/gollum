use std::collections::BTreeMap;
use std::time::Duration;

use gollum_room_protocol::{
    ChatMessage, CloseReason, JoinResponse, LeaveReason, ParticipantPresence, QualityPolicy,
    RoomSummary, SignalData,
};

use crate::error::RoomError;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConnectionState {
    #[default]
    Idle,
    Joining,
    Connecting,
    Connected,
    Reconnecting,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteMediaState {
    pub camera: bool,
    pub microphone: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoomSnapshot {
    pub connection: ConnectionState,
    pub room: Option<RoomSummary>,
    pub self_participant: Option<ParticipantPresence>,
    pub participants: Vec<ParticipantPresence>,
    pub chat: Vec<ChatMessage>,
    pub remote_media: BTreeMap<String, RemoteMediaState>,
    pub quality: Option<QualityPolicy>,
    pub closed_reason: Option<CloseReason>,
    pub closed_by: Option<String>,
    pub closed_at: Option<String>,
    pub last_error: Option<RoomError>,
    pub reconnect_attempt: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomCommand {
    Join {
        room_id: String,
        password: Option<String>,
    },
    Leave,
    SendChat {
        text: String,
    },
    SetAdmin {
        user_id: String,
    },
    CloseRoom,
    SendMediaState {
        camera: bool,
        microphone: bool,
    },
    SendRelayState {
        relay: bool,
    },
    SendSignal {
        to: String,
        data: SignalData,
    },
    Ping {
        ts: Option<i64>,
    },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomEvent {
    ConnectionState(ConnectionState),
    Joined(RoomSnapshot),
    RoomState(RoomSnapshot),
    ParticipantJoined(ParticipantPresence),
    ParticipantLeft {
        user_id: String,
        reason: LeaveReason,
        new_admin_user_id: Option<String>,
    },
    AdminChanged {
        admin_user_id: String,
        participants: Vec<ParticipantPresence>,
    },
    Chat(ChatMessage),
    Signal {
        from: String,
        data: SignalData,
    },
    MediaState {
        from: String,
        camera: bool,
        microphone: bool,
    },
    QualityPolicy(QualityPolicy),
    RoomClosed {
        reason: CloseReason,
        closed_by: Option<String>,
        closed_at: String,
    },
    Error(RoomError),
    Pong {
        ts: Option<i64>,
    },
    Left,
}

impl RoomEvent {
    pub fn from_join_response(response: JoinResponse, self_id: &str) -> Self {
        let self_presence = ParticipantPresence::from_participant(response.participant, true);
        let participants = response
            .participants
            .into_iter()
            .map(|participant| {
                let online = participant.user_id == self_id;
                ParticipantPresence::from_participant(participant, online)
            })
            .collect();
        Self::Joined(RoomSnapshot {
            connection: ConnectionState::Connecting,
            room: Some(response.room),
            self_participant: Some(self_presence),
            participants,
            ..RoomSnapshot::default()
        })
    }
}

#[derive(Clone, Debug)]
pub struct ReconnectPolicy {
    pub initial_delay: Duration,
    pub max_delay: Duration,
    pub max_attempts: Option<u32>,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(10),
            max_attempts: None,
        }
    }
}

impl ReconnectPolicy {
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let exponent = attempt.saturating_sub(1).min(16);
        let factor = 1_u32 << exponent;
        self.initial_delay
            .saturating_mul(factor)
            .min(self.max_delay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_backoff_doubles_and_caps() {
        let policy = ReconnectPolicy::default();
        assert_eq!(policy.delay_for_attempt(1), Duration::from_secs(1));
        assert_eq!(policy.delay_for_attempt(2), Duration::from_secs(2));
        assert_eq!(policy.delay_for_attempt(3), Duration::from_secs(4));
        assert_eq!(policy.delay_for_attempt(4), Duration::from_secs(8));
        assert_eq!(policy.delay_for_attempt(5), Duration::from_secs(10));
        assert_eq!(policy.delay_for_attempt(10), Duration::from_secs(10));
    }
}
