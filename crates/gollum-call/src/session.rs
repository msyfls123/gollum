use std::time::Duration;

use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use gollum_auth::auth::SessionCookie;
use gollum_room_protocol::{
    ClientMessage, JoinResponse, ParticipantPresence, ServerMessage, SignalData,
};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use crate::error::RoomError;
use crate::http::{RoomClientConfig, RoomHttpClient};
use crate::model::{
    ConnectionState, ReconnectPolicy, RemoteMediaState, RoomCommand, RoomEvent, RoomSnapshot,
};
use crate::ws::{connect_room_websocket, RoomWebSocket};

pub const MAX_CHAT_CHARS: usize = 2000;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug)]
pub struct RoomSessionConfig {
    pub client: RoomClientConfig,
    pub reconnect: ReconnectPolicy,
}

impl RoomSessionConfig {
    pub fn production(cookie: Option<SessionCookie>) -> Self {
        Self {
            client: RoomClientConfig::production(cookie),
            reconnect: ReconnectPolicy::default(),
        }
    }

    pub fn new(
        http_base_url: reqwest::Url,
        cookie: Option<SessionCookie>,
    ) -> Result<Self, RoomError> {
        Ok(Self {
            client: RoomClientConfig::new(http_base_url, cookie)?,
            reconnect: ReconnectPolicy::default(),
        })
    }
}

pub struct RoomSession {
    commands: mpsc::Sender<RoomCommand>,
    events: mpsc::UnboundedReceiver<RoomEvent>,
    state: watch::Receiver<RoomSnapshot>,
    task: JoinHandle<()>,
}

impl RoomSession {
    /// Spawns the room actor. Must be called from within a Tokio runtime
    /// (the application will own a long-lived runtime for call/media tasks).
    pub fn spawn(config: RoomSessionConfig) -> Result<Self, RoomError> {
        let http = RoomHttpClient::new(config.client)?;
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
            RoomError::Protocol("RoomSession::spawn requires a Tokio runtime".to_string())
        })?;
        let (command_tx, command_rx) = mpsc::channel(64);
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (state_tx, state_rx) = watch::channel(RoomSnapshot::default());
        let actor = Actor {
            http,
            reconnect: config.reconnect,
            events: event_tx,
            state_tx,
            snapshot: RoomSnapshot::default(),
        };
        let task = runtime.spawn(run_session(actor, command_rx));
        Ok(Self {
            commands: command_tx,
            events: event_rx,
            state: state_rx,
            task,
        })
    }

    pub async fn send_command(&self, command: RoomCommand) -> Result<(), RoomError> {
        self.commands
            .send(command)
            .await
            .map_err(|_| RoomError::Closed)
    }

    pub async fn join(
        &self,
        room_id: impl Into<String>,
        password: Option<String>,
    ) -> Result<(), RoomError> {
        let room_id = room_id.into();
        let room_id = room_id.trim();
        if room_id.is_empty() {
            return Err(RoomError::InvalidInput(
                "Room id cannot be empty".to_string(),
            ));
        }
        self.send_command(RoomCommand::Join {
            room_id: room_id.to_string(),
            password,
        })
        .await
    }

    pub async fn leave(&self) -> Result<(), RoomError> {
        self.send_command(RoomCommand::Leave).await
    }

    pub async fn send_chat(&self, text: impl Into<String>) -> Result<(), RoomError> {
        let text = text.into();
        let text = validate_chat_text(&text)?;
        self.send_command(RoomCommand::SendChat { text }).await
    }

    pub async fn set_admin(&self, user_id: impl Into<String>) -> Result<(), RoomError> {
        let user_id = user_id.into();
        let user_id = user_id.trim();
        if user_id.is_empty() {
            return Err(RoomError::InvalidInput(
                "User id cannot be empty".to_string(),
            ));
        }
        self.send_command(RoomCommand::SetAdmin {
            user_id: user_id.to_string(),
        })
        .await
    }

    pub async fn close_room(&self) -> Result<(), RoomError> {
        self.send_command(RoomCommand::CloseRoom).await
    }

    pub async fn send_media_state(
        &self,
        camera: bool,
        microphone: bool,
    ) -> Result<(), RoomError> {
        self.send_command(RoomCommand::SendMediaState {
            camera,
            microphone,
        })
        .await
    }

    pub async fn send_relay_state(&self, relay: bool) -> Result<(), RoomError> {
        self.send_command(RoomCommand::SendRelayState { relay }).await
    }

    pub async fn send_signal(
        &self,
        to: impl Into<String>,
        data: SignalData,
    ) -> Result<(), RoomError> {
        let to = to.into();
        let to = to.trim();
        if to.is_empty() {
            return Err(RoomError::InvalidInput(
                "Signal target cannot be empty".to_string(),
            ));
        }
        self.send_command(RoomCommand::SendSignal {
            to: to.to_string(),
            data,
        })
        .await
    }

    pub async fn ping(&self, ts: Option<i64>) -> Result<(), RoomError> {
        self.send_command(RoomCommand::Ping { ts }).await
    }

    /// Detaches the event stream from the session so a driver can `select!` on
    /// incoming events while still sending commands through `&self`.
    ///
    /// After calling this, `recv`/`try_recv` on the session yield nothing;
    /// drive the returned receiver instead.
    pub fn take_events(&mut self) -> mpsc::UnboundedReceiver<RoomEvent> {
        let (_, replacement) = mpsc::unbounded_channel();
        std::mem::replace(&mut self.events, replacement)
    }

    pub async fn recv(&mut self) -> Option<RoomEvent> {
        self.events.recv().await
    }

    pub fn try_recv(&mut self) -> Result<RoomEvent, mpsc::error::TryRecvError> {
        self.events.try_recv()
    }

    pub fn snapshot(&self) -> RoomSnapshot {
        self.state.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<RoomSnapshot> {
        self.state.clone()
    }

    pub async fn shutdown(self) {
        let RoomSession {
            commands, task, ..
        } = self;
        let _ = commands.send(RoomCommand::Shutdown).await;
        let _ = task.await;
    }
}

pub(crate) fn validate_chat_text(text: &str) -> Result<String, RoomError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(RoomError::InvalidInput(
            "Chat message cannot be empty".to_string(),
        ));
    }
    if trimmed.chars().count() > MAX_CHAT_CHARS {
        return Err(RoomError::InvalidInput(format!(
            "Chat message cannot exceed {MAX_CHAT_CHARS} characters"
        )));
    }
    Ok(trimmed.to_string())
}

struct Actor {
    http: RoomHttpClient,
    reconnect: ReconnectPolicy,
    events: mpsc::UnboundedSender<RoomEvent>,
    state_tx: watch::Sender<RoomSnapshot>,
    snapshot: RoomSnapshot,
}

enum SessionEnd {
    Shutdown,
    Left,
    RoomClosed,
    Failed(RoomError),
}

enum ConnectionEnd {
    Shutdown,
    Left,
    RoomClosed,
    Fatal(RoomError),
    Disconnected(RoomError),
}

enum ReconnectOutcome {
    Ready,
    End(SessionEnd),
}

impl Actor {
    fn emit(&self, event: RoomEvent) {
        let _ = self.events.send(event);
    }

    fn update_snapshot(&mut self, mutate: impl FnOnce(&mut RoomSnapshot)) {
        mutate(&mut self.snapshot);
        let _ = self.state_tx.send(self.snapshot.clone());
    }

    fn set_connection(&mut self, connection: ConnectionState) {
        if self.snapshot.connection == connection {
            return;
        }
        self.update_snapshot(|snapshot| snapshot.connection = connection);
        self.emit(RoomEvent::ConnectionState(connection));
    }

    fn set_error(&mut self, error: RoomError) {
        self.update_snapshot(|snapshot| snapshot.last_error = Some(error.clone()));
        self.emit(RoomEvent::Error(error));
    }

    fn begin_join(&mut self) {
        self.snapshot = RoomSnapshot {
            connection: ConnectionState::Joining,
            ..RoomSnapshot::default()
        };
        let _ = self.state_tx.send(self.snapshot.clone());
        self.emit(RoomEvent::ConnectionState(ConnectionState::Joining));
    }

    fn apply_join_response(&mut self, response: JoinResponse) {
        let self_id = response.participant.user_id.clone();
        let self_presence = ParticipantPresence::from_participant(response.participant, true);
        let participants = response
            .participants
            .into_iter()
            .map(|participant| {
                let online = participant.user_id == self_id;
                ParticipantPresence::from_participant(participant, online)
            })
            .collect();

        self.snapshot = RoomSnapshot {
            connection: ConnectionState::Connecting,
            room: Some(response.room),
            self_participant: Some(self_presence),
            participants,
            ..RoomSnapshot::default()
        };
        let _ = self.state_tx.send(self.snapshot.clone());
        self.emit(RoomEvent::ConnectionState(ConnectionState::Connecting));
        self.emit(RoomEvent::Joined(self.snapshot.clone()));
    }

    fn finish_left(&mut self) {
        self.snapshot = RoomSnapshot::default();
        let _ = self.state_tx.send(self.snapshot.clone());
        self.emit(RoomEvent::ConnectionState(ConnectionState::Idle));
        self.emit(RoomEvent::Left);
    }

    async fn run_connection_loop(
        &mut self,
        room_id: &str,
        commands: &mut mpsc::Receiver<RoomCommand>,
    ) -> SessionEnd {
        let mut attempt: u32 = 0;
        loop {
            let connect = tokio::time::timeout(
                CONNECT_TIMEOUT,
                connect_room_websocket(&self.http, room_id),
            )
            .await;

            let socket = match connect {
                Ok(Ok(socket)) => {
                    attempt = 0;
                    socket
                }
                Ok(Err(error)) => {
                    if is_fatal_connect_error(&error) {
                        return SessionEnd::Failed(error);
                    }
                    match self.wait_to_reconnect(&mut attempt, error, commands).await {
                        ReconnectOutcome::Ready => continue,
                        ReconnectOutcome::End(end) => return end,
                    }
                }
                Err(_) => {
                    let error =
                        RoomError::WebSocket("WebSocket connection timed out".to_string());
                    match self.wait_to_reconnect(&mut attempt, error, commands).await {
                        ReconnectOutcome::Ready => continue,
                        ReconnectOutcome::End(end) => return end,
                    }
                }
            };

            match self.connection_loop(socket, commands).await {
                ConnectionEnd::Shutdown => return SessionEnd::Shutdown,
                ConnectionEnd::Left => return SessionEnd::Left,
                ConnectionEnd::RoomClosed => return SessionEnd::RoomClosed,
                ConnectionEnd::Fatal(error) => return SessionEnd::Failed(error),
                ConnectionEnd::Disconnected(error) => {
                    match self.wait_to_reconnect(&mut attempt, error, commands).await {
                        ReconnectOutcome::Ready => continue,
                        ReconnectOutcome::End(end) => return end,
                    }
                }
            }
        }
    }

    async fn wait_to_reconnect(
        &mut self,
        attempt: &mut u32,
        error: RoomError,
        commands: &mut mpsc::Receiver<RoomCommand>,
    ) -> ReconnectOutcome {
        *attempt = attempt.saturating_add(1);
        if let Some(max_attempts) = self.reconnect.max_attempts {
            if *attempt > max_attempts {
                return ReconnectOutcome::End(SessionEnd::Failed(
                    RoomError::ConnectionLost(error.to_string()),
                ));
            }
        }

        let delay = self.reconnect.delay_for_attempt(*attempt);
        let previous = self.snapshot.connection;
        self.update_snapshot(|snapshot| {
            snapshot.connection = ConnectionState::Reconnecting;
            snapshot.reconnect_attempt = *attempt;
            snapshot.last_error = Some(error.clone());
        });
        if previous != ConnectionState::Reconnecting {
            self.emit(RoomEvent::ConnectionState(ConnectionState::Reconnecting));
        }

        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                _ = &mut sleep => return ReconnectOutcome::Ready,
                command = commands.recv() => {
                    match command {
                        Some(RoomCommand::Leave) => {
                            return ReconnectOutcome::End(SessionEnd::Left);
                        }
                        Some(RoomCommand::Shutdown) | None => {
                            return ReconnectOutcome::End(SessionEnd::Shutdown);
                        }
                        Some(_) => {
                            self.emit(RoomEvent::Error(RoomError::NotConnected));
                        }
                    }
                }
            }
        }
    }

    async fn connection_loop(
        &mut self,
        socket: RoomWebSocket,
        commands: &mut mpsc::Receiver<RoomCommand>,
    ) -> ConnectionEnd {
        let (mut writer, mut reader) = socket.split();
        loop {
            tokio::select! {
                command = commands.recv() => {
                    let Some(command) = command else {
                        let _ = writer.close().await;
                        return ConnectionEnd::Shutdown;
                    };
                    match command {
                        RoomCommand::Shutdown => {
                            let _ = writer.close().await;
                            return ConnectionEnd::Shutdown;
                        }
                        RoomCommand::Leave => {
                            let _ = send_client_message(&mut writer, &ClientMessage::Leave).await;
                            let _ = writer.close().await;
                            return ConnectionEnd::Left;
                        }
                        RoomCommand::Join { .. } => {
                            self.emit(RoomEvent::Error(RoomError::Protocol(
                                "already joined a room".to_string(),
                            )));
                        }
                        RoomCommand::SendChat { text } => {
                            match validate_chat_text(&text) {
                                Ok(text) => {
                                    if let Err(error) = send_client_message(
                                        &mut writer,
                                        &ClientMessage::Chat { text },
                                    )
                                    .await
                                    {
                                        return ConnectionEnd::Disconnected(error);
                                    }
                                }
                                Err(error) => self.emit(RoomEvent::Error(error)),
                            }
                        }
                        RoomCommand::SetAdmin { user_id } => {
                            let user_id = user_id.trim();
                            if user_id.is_empty() {
                                self.emit(RoomEvent::Error(RoomError::InvalidInput(
                                    "User id cannot be empty".to_string(),
                                )));
                            } else if let Err(error) = send_client_message(
                                &mut writer,
                                &ClientMessage::SetAdmin {
                                    user_id: user_id.to_string(),
                                },
                            )
                            .await
                            {
                                return ConnectionEnd::Disconnected(error);
                            }
                        }
                        RoomCommand::CloseRoom => {
                            if let Err(error) = send_client_message(
                                &mut writer,
                                &ClientMessage::CloseRoom,
                            )
                            .await
                            {
                                return ConnectionEnd::Disconnected(error);
                            }
                        }
                        RoomCommand::SendMediaState { camera, microphone } => {
                            if let Err(error) = send_client_message(
                                &mut writer,
                                &ClientMessage::MediaState { camera, microphone },
                            )
                            .await
                            {
                                return ConnectionEnd::Disconnected(error);
                            }
                        }
                        RoomCommand::SendRelayState { relay } => {
                            if let Err(error) = send_client_message(
                                &mut writer,
                                &ClientMessage::RelayState { relay },
                            )
                            .await
                            {
                                return ConnectionEnd::Disconnected(error);
                            }
                        }
                        RoomCommand::SendSignal { to, data } => {
                            let to = to.trim();
                            if to.is_empty() {
                                self.emit(RoomEvent::Error(RoomError::InvalidInput(
                                    "Signal target cannot be empty".to_string(),
                                )));
                            } else if let Err(error) = send_client_message(
                                &mut writer,
                                &ClientMessage::Signal {
                                    to: to.to_string(),
                                    data,
                                },
                            )
                            .await
                            {
                                return ConnectionEnd::Disconnected(error);
                            }
                        }
                        RoomCommand::Ping { ts } => {
                            if let Err(error) = send_client_message(
                                &mut writer,
                                &ClientMessage::Ping { ts },
                            )
                            .await
                            {
                                return ConnectionEnd::Disconnected(error);
                            }
                        }
                    }
                }
                message = reader.next() => {
                    match message {
                        Some(Ok(Message::Text(text))) => {
                            let text = text.to_string();
                            if let Some(end) = self.handle_server_text(&text) {
                                let _ = writer.close().await;
                                return end;
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            if writer.send(Message::Pong(payload)).await.is_err() {
                                return ConnectionEnd::Disconnected(RoomError::WebSocket(
                                    "failed to send pong".to_string(),
                                ));
                            }
                        }
                        Some(Ok(Message::Close(frame))) => {
                            let code = frame.map(|frame| u16::from(frame.code));
                            return match code {
                                Some(4001) | Some(4002) => {
                                    ConnectionEnd::Fatal(RoomError::RoomClosed)
                                }
                                Some(4003) => ConnectionEnd::Fatal(RoomError::Left),
                                Some(4004) => ConnectionEnd::Fatal(RoomError::Unauthorized),
                                Some(4005) => ConnectionEnd::Fatal(RoomError::Replaced),
                                _ => ConnectionEnd::Disconnected(RoomError::WebSocket(
                                    "connection closed".to_string(),
                                )),
                            };
                        }
                        Some(Ok(Message::Pong(_)))
                        | Some(Ok(Message::Binary(_)))
                        | Some(Ok(Message::Frame(_))) => {}
                        Some(Err(error)) => {
                            return ConnectionEnd::Disconnected(RoomError::WebSocket(
                                error.to_string(),
                            ));
                        }
                        None => {
                            return ConnectionEnd::Disconnected(RoomError::WebSocket(
                                "connection closed".to_string(),
                            ));
                        }
                    }
                }
            }
        }
    }

    fn handle_server_text(&mut self, input: &str) -> Option<ConnectionEnd> {
        match ServerMessage::parse_str(input) {
            Ok(Some(message)) => self.handle_server_message(message),
            Ok(None) => None,
            Err(error) => {
                self.emit(RoomEvent::Error(RoomError::Protocol(error.to_string())));
                None
            }
        }
    }

    fn handle_server_message(&mut self, message: ServerMessage) -> Option<ConnectionEnd> {
        match message {
            ServerMessage::RoomState {
                room,
                self_,
                participants,
                recent_messages,
            } => {
                let previous = self.snapshot.connection;
                let mut chat = recent_messages;
                if chat.len() > 200 {
                    let excess = chat.len() - 200;
                    chat.drain(0..excess);
                }
                self.update_snapshot(|snapshot| {
                    snapshot.connection = ConnectionState::Connected;
                    snapshot.room = Some(room);
                    snapshot.self_participant = Some(self_);
                    snapshot.participants = participants;
                    snapshot.chat = chat;
                    snapshot.remote_media.clear();
                    snapshot.last_error = None;
                    snapshot.reconnect_attempt = 0;
                });
                if previous != ConnectionState::Connected {
                    self.emit(RoomEvent::ConnectionState(ConnectionState::Connected));
                }
                self.emit(RoomEvent::RoomState(self.snapshot.clone()));
                None
            }
            ServerMessage::ParticipantJoined { participant } => {
                let self_id = self
                    .snapshot
                    .self_participant
                    .as_ref()
                    .map(|self_| self_.user_id.clone());
                self.update_snapshot(|snapshot| {
                    if self_id.as_deref() == Some(participant.user_id.as_str()) {
                        snapshot.self_participant = Some(participant.clone());
                    } else if let Some(existing) = snapshot
                        .participants
                        .iter_mut()
                        .find(|item| item.user_id == participant.user_id)
                    {
                        *existing = participant.clone();
                    } else {
                        snapshot.participants.push(participant.clone());
                    }
                    snapshot
                        .participants
                        .sort_by_key(|item| item.join_order);
                });
                self.emit(RoomEvent::ParticipantJoined(participant));
                None
            }
            ServerMessage::ParticipantLeft {
                user_id,
                reason,
                new_admin_user_id,
            } => {
                self.update_snapshot(|snapshot| {
                    snapshot.participants.retain(|item| item.user_id != user_id);
                    snapshot.remote_media.remove(&user_id);
                    if let Some(new_admin_user_id) = new_admin_user_id.as_ref() {
                        if let Some(room) = snapshot.room.as_mut() {
                            room.admin_user_id = new_admin_user_id.clone();
                        }
                    }
                });
                self.emit(RoomEvent::ParticipantLeft {
                    user_id,
                    reason,
                    new_admin_user_id,
                });
                None
            }
            ServerMessage::AdminChanged {
                admin_user_id,
                participants,
            } => {
                self.update_snapshot(|snapshot| {
                    if let Some(room) = snapshot.room.as_mut() {
                        room.admin_user_id = admin_user_id.clone();
                    }
                    if let Some(self_id) = snapshot
                        .self_participant
                        .as_ref()
                        .map(|self_| self_.user_id.clone())
                    {
                        if let Some(updated) = participants
                            .iter()
                            .find(|participant| participant.user_id == self_id)
                        {
                            snapshot.self_participant = Some(updated.clone());
                        }
                    }
                    snapshot.participants = participants.clone();
                });
                self.emit(RoomEvent::AdminChanged {
                    admin_user_id,
                    participants,
                });
                None
            }
            ServerMessage::Signal { from, data } => {
                self.emit(RoomEvent::Signal { from, data });
                None
            }
            ServerMessage::Chat { message } => {
                if self
                    .snapshot
                    .chat
                    .iter()
                    .any(|existing| existing.id == message.id)
                {
                    return None;
                }
                self.update_snapshot(|snapshot| {
                    snapshot.chat.push(message.clone());
                    if snapshot.chat.len() > 200 {
                        let excess = snapshot.chat.len() - 200;
                        snapshot.chat.drain(0..excess);
                    }
                });
                self.emit(RoomEvent::Chat(message));
                None
            }
            ServerMessage::MediaState {
                from,
                camera,
                microphone,
            } => {
                self.update_snapshot(|snapshot| {
                    snapshot
                        .remote_media
                        .insert(from.clone(), RemoteMediaState { camera, microphone });
                });
                self.emit(RoomEvent::MediaState {
                    from,
                    camera,
                    microphone,
                });
                None
            }
            ServerMessage::QualityPolicy(policy) => {
                self.update_snapshot(|snapshot| snapshot.quality = Some(policy.clone()));
                self.emit(RoomEvent::QualityPolicy(policy));
                None
            }
            ServerMessage::RoomClosed {
                reason,
                closed_by,
                closed_at,
            } => {
                let previous = self.snapshot.connection;
                self.update_snapshot(|snapshot| {
                    snapshot.connection = ConnectionState::Closed;
                    snapshot.closed_reason = Some(reason);
                    snapshot.closed_by = closed_by.clone();
                    snapshot.closed_at = Some(closed_at.clone());
                });
                if previous != ConnectionState::Closed {
                    self.emit(RoomEvent::ConnectionState(ConnectionState::Closed));
                }
                self.emit(RoomEvent::RoomClosed {
                    reason,
                    closed_by,
                    closed_at,
                });
                Some(ConnectionEnd::RoomClosed)
            }
            ServerMessage::Error { code, message } => {
                self.set_error(RoomError::from_code(&code, &message));
                None
            }
            ServerMessage::Pong { ts } => {
                self.emit(RoomEvent::Pong { ts });
                None
            }
        }
    }
}

async fn run_session(mut actor: Actor, mut commands: mpsc::Receiver<RoomCommand>) {
    loop {
        let Some((room_id, password)) = wait_for_join(&mut actor, &mut commands).await else {
            return;
        };

        actor.begin_join();
        match actor.http.join_room(&room_id, password.as_deref()).await {
            Ok(response) => actor.apply_join_response(response),
            Err(error) => {
                actor.set_connection(ConnectionState::Idle);
                actor.set_error(error);
                continue;
            }
        }

        match actor.run_connection_loop(&room_id, &mut commands).await {
            SessionEnd::Shutdown => return,
            SessionEnd::Left => actor.finish_left(),
            SessionEnd::RoomClosed => {}
            SessionEnd::Failed(error) => {
                actor.set_connection(ConnectionState::Closed);
                actor.set_error(error);
            }
        }
    }
}

async fn wait_for_join(
    actor: &mut Actor,
    commands: &mut mpsc::Receiver<RoomCommand>,
) -> Option<(String, Option<String>)> {
    loop {
        match commands.recv().await {
            Some(RoomCommand::Join { room_id, password }) => return Some((room_id, password)),
            Some(RoomCommand::Shutdown) | None => return None,
            Some(RoomCommand::Leave) => actor.emit(RoomEvent::Left),
            Some(_) => actor.emit(RoomEvent::Error(RoomError::NotConnected)),
        }
    }
}

fn is_fatal_connect_error(error: &RoomError) -> bool {
    matches!(
        error,
        RoomError::Unauthorized
            | RoomError::RoomNotFound
            | RoomError::RoomClosed
            | RoomError::RoomFull
            | RoomError::PasswordRequired
            | RoomError::InvalidPassword
            | RoomError::Left
            | RoomError::Replaced
            | RoomError::NotParticipant
            | RoomError::Forbidden(_)
            | RoomError::BadRequest(_)
            | RoomError::InvalidUrl(_)
            | RoomError::Protocol(_)
            | RoomError::InvalidInput(_)
    )
}

async fn send_client_message(
    writer: &mut SplitSink<RoomWebSocket, Message>,
    message: &ClientMessage,
) -> Result<(), RoomError> {
    let json = serde_json::to_string(message)?;
    writer
        .send(Message::text(json))
        .await
        .map_err(|error| RoomError::WebSocket(error.to_string()))
}
