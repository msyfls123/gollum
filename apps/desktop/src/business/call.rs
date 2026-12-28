//! GPUI binding for the single active CallRoom call.
//!
//! `CallService` owns one `CallMediaSession` at a time (Phase M2 single call),
//! bridges its Tokio state/event channels back to the UI thread, and forwards
//! raw camera frames from the shared `MediaService` into the session's VP8
//! encoder. Network, WebRTC and encoding work never run on the UI thread.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use gpui::{AppContext as _, Context, EventEmitter, RenderImage, Task};
use tokio::sync::broadcast;

use gollum_call::{
    CallEvent, CallMediaConfig, CallMediaSession, CallSnapshot, ConnectionState, RoomClientConfig,
    RoomEvent, RoomHttpClient, gollum_room_protocol::{CreateRoomRequest, RoomSummary},
};

use crate::auth::SessionCookie;
use crate::controller;
use crate::media::{VideoFrame, preview_image_from_frame};

fn call_runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("gollum-call")
            .build()
            .expect("failed to create the CallRoom runtime")
    })
}

/// Account identity that owns the active call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallAccount {
    pub id: String,
    pub email: String,
}

const OTHER_ACCOUNT_CALL_MESSAGE: &str =
    "Another account is already in a call. Leave that call before using calls in this account.";

/// Events emitted by [`CallService`] for views to react to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallServiceEvent {
    /// A room was created from the lobby; the view should join it.
    RoomCreated {
        account_id: String,
        room_id: String,
        password: Option<String>,
    },
}

impl EventEmitter<CallServiceEvent> for CallService {}

/// Application-wide CallRoom state shared by all windows.
pub struct CallService {
    relay_only: bool,
    local_video: bool,
    local_audio: bool,
    microphone_muted: bool,
    snapshot: CallSnapshot,
    remote_previews: BTreeMap<String, Arc<RenderImage>>,
    error: Option<String>,
    rooms: Vec<RoomSummary>,
    rooms_loading: bool,
    rooms_error: Option<String>,
    rooms_generation: u64,
    creating_room: bool,
    create_room_error: Option<String>,
    rooms_task: Option<Task<()>>,
    create_task: Option<Task<()>>,
    session_cookie: Option<SessionCookie>,
    active_account: Option<CallAccount>,
    session: Option<CallMediaSession>,
    generation: u64,
    state_task: Option<Task<()>>,
    events_task: Option<Task<()>>,
    frames_task: Option<Task<()>>,
    audio_frames_task: Option<Task<()>>,
    remote_videos_task: Option<Task<()>>,
    remote_audio_task: Option<Task<()>>,
}

impl CallService {
    pub fn new() -> Self {
        Self {
            relay_only: false,
            local_video: false,
            local_audio: false,
            microphone_muted: false,
            snapshot: CallSnapshot::default(),
            remote_previews: BTreeMap::new(),
            error: None,
            rooms: Vec::new(),
            rooms_loading: false,
            rooms_error: None,
            rooms_generation: 0,
            creating_room: false,
            create_room_error: None,
            rooms_task: None,
            create_task: None,
            session_cookie: None,
            active_account: None,
            session: None,
            generation: 0,
            state_task: None,
            events_task: None,
            frames_task: None,
            audio_frames_task: None,
            remote_videos_task: None,
            remote_audio_task: None,
        }
    }

    pub fn relay_only(&self) -> bool {
        self.relay_only
    }

    pub fn set_relay_only(&mut self, relay_only: bool, cx: &mut Context<Self>) {
        if self.relay_only != relay_only {
            self.relay_only = relay_only;
            cx.notify();
        }
    }

    pub fn snapshot(&self) -> &CallSnapshot {
        &self.snapshot
    }

    /// Latest converted preview image per remote peer user id.
    pub fn remote_previews(&self) -> &BTreeMap<String, Arc<RenderImage>> {
        &self.remote_previews
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn is_active(&self) -> bool {
        self.session.is_some()
    }

    pub fn active_account_email(&self) -> Option<&str> {
        self.active_account
            .as_ref()
            .map(|account| account.email.as_str())
    }

    /// Returns true when an active call belongs to a different account (or no
    /// account context is available), so this window must not touch it.
    pub fn is_blocked_for(&self, account_id: Option<&str>) -> bool {
        account_call_blocked(
            self.session.is_some(),
            self.active_account
                .as_ref()
                .map(|account| account.id.as_str()),
            account_id,
        )
    }

    pub fn connection(&self) -> ConnectionState {
        self.snapshot.room.connection
    }

    pub fn rooms(&self) -> &[RoomSummary] {
        &self.rooms
    }

    pub fn rooms_loading(&self) -> bool {
        self.rooms_loading
    }

    pub fn rooms_error(&self) -> Option<&str> {
        self.rooms_error.as_deref()
    }

    pub fn creating_room(&self) -> bool {
        self.creating_room
    }

    pub fn create_room_error(&self) -> Option<&str> {
        self.create_room_error.as_deref()
    }

    /// Loads the active room list from the dashboard.
    pub fn load_rooms(&mut self, cookie: Option<SessionCookie>, cx: &mut Context<Self>) {
        if self.rooms_loading {
            return;
        }
        let Some(cookie) = cookie else {
            self.rooms_error = Some("Sign in to view rooms.".to_string());
            cx.notify();
            return;
        };
        let client = match RoomHttpClient::new(RoomClientConfig::production(Some(cookie))) {
            Ok(client) => client,
            Err(error) => {
                self.rooms_error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        self.rooms_loading = true;
        self.rooms_error = None;
        self.rooms_generation = self.rooms_generation.wrapping_add(1);
        let generation = self.rooms_generation;
        cx.notify();
        let handle = call_runtime().spawn(async move { client.list_rooms().await });
        let task = cx.spawn(async move |this, cx| {
            let result = handle.await;
            let _ = this.update(cx, |service, cx| {
                if service.rooms_generation != generation {
                    return;
                }
                service.rooms_loading = false;
                match result {
                    Ok(Ok(rooms)) => {
                        service.rooms = rooms;
                        service.rooms_error = None;
                    }
                    Ok(Err(error)) => service.rooms_error = Some(error.to_string()),
                    Err(error) => {
                        service.rooms_error = Some(format!("Unable to load rooms: {error}"));
                    }
                }
                cx.notify();
            });
        });
        self.rooms_task = Some(task);
    }

    /// Creates a room and emits [`CallServiceEvent::RoomCreated`] on success so
    /// the view can join it. Validation failures are stored in
    /// `create_room_error`.
    pub fn create_room(
        &mut self,
        name: String,
        max_participants: u32,
        password: Option<String>,
        account: Option<CallAccount>,
        cookie: Option<SessionCookie>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(account) = account else {
            return self.fail_create_room("Sign in to create a room.", cx);
        };
        if self.session.is_some() {
            if self.is_blocked_for(Some(&account.id)) {
                return self.fail_create_room(OTHER_ACCOUNT_CALL_MESSAGE, cx);
            }
            return self.fail_create_room("Leave the current call before creating another room.", cx);
        }
        let name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > 50 {
            return self.fail_create_room("Room name must be 1-50 characters.", cx);
        }
        if !(2..=4).contains(&max_participants) {
            return self.fail_create_room(
                "Room capacity must be between 2 and 4 participants.",
                cx,
            );
        }
        let password = password
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        if let Some(password) = &password
            && !(4..=64).contains(&password.chars().count())
        {
            return self.fail_create_room("Room password must be 4-64 characters.", cx);
        }
        if self.creating_room {
            return self.fail_create_room("A room is already being created.", cx);
        }
        let Some(cookie) = cookie else {
            return self.fail_create_room("Sign in to create a room.", cx);
        };
        let client = match RoomHttpClient::new(RoomClientConfig::production(Some(cookie))) {
            Ok(client) => client,
            Err(error) => return self.fail_create_room(&error.to_string(), cx),
        };
        self.creating_room = true;
        self.create_room_error = None;
        cx.notify();
        let request = CreateRoomRequest {
            name,
            max_participants,
            password: password.clone(),
        };
        let account_id = account.id;
        let join_password = password;
        let handle = call_runtime().spawn(async move { client.create_room(&request).await });
        let task = cx.spawn(async move |this, cx| {
            let result = handle.await;
            let _ = this.update(cx, |service, cx| {
                service.creating_room = false;
                match result {
                    Ok(Ok(response)) => {
                        service.create_room_error = None;
                        service.rooms.retain(|room| room.id != response.room.id);
                        service.rooms.insert(0, response.room.clone());
                        cx.emit(CallServiceEvent::RoomCreated {
                            account_id: account_id.clone(),
                            room_id: response.room.id,
                            password: join_password,
                        });
                    }
                    Ok(Err(error)) => service.create_room_error = Some(error.to_string()),
                    Err(error) => {
                        service.create_room_error = Some(format!("Unable to create room: {error}"));
                    }
                }
                cx.notify();
            });
        });
        self.create_task = Some(task);
        Ok(())
    }

    fn fail_create_room(
        &mut self,
        message: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let message = message.to_string();
        self.create_room_error = Some(message.clone());
        cx.notify();
        Err(message)
    }

    /// Transfers room admin to another participant.
    pub fn set_admin(&mut self, user_id: impl Into<String>) -> Result<(), String> {
        let Some(session) = &self.session else {
            return Err("Join a room before changing the admin.".to_string());
        };
        session
            .set_admin(user_id)
            .map_err(|error| error.to_string())
    }

    /// Asks the server to close the current room.
    pub fn close_room(&mut self) -> Result<(), String> {
        let Some(session) = &self.session else {
            return Err("Join a room before closing it.".to_string());
        };
        session.close_room().map_err(|error| error.to_string())
    }

    /// Joins `room_id` in a single active call. The caller must pass the
    /// account's session cookie; `local_video` is derived from the shared
    /// camera capture state.
    pub fn join(
        &mut self,
        room_id: String,
        password: Option<String>,
        account: Option<CallAccount>,
        cookie: Option<SessionCookie>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(account) = account else {
            return self.fail("Sign in to join a call.", cx);
        };
        if self.session.is_some() {
            if self.is_blocked_for(Some(&account.id)) {
                return self.fail(OTHER_ACCOUNT_CALL_MESSAGE, cx);
            }
            return self.fail("Leave the current call before joining another room.", cx);
        }
        let room_id = room_id.trim().to_string();
        if room_id.is_empty() {
            return self.fail("Room ID cannot be empty.", cx);
        }
        let Some(cookie) = cookie else {
            return self.fail("Sign in to join a call.", cx);
        };
        let password = password
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());

        let media = controller::media_service(cx);
        let (local_video, frames_rx) = match media {
            Some(media) => {
                let service = media.read(cx);
                (service.is_capture_active(), Some(service.subscribe_frames()))
            }
            None => (false, None),
        };
        let audio = controller::audio_service(cx);
        let (local_audio, microphone_muted, audio_frames_rx) = match &audio {
            Some(audio) => {
                let service = audio.read(cx);
                (
                    service.is_capture_active(),
                    service.is_muted(),
                    Some(service.subscribe_frames()),
                )
            }
            None => (false, false, None),
        };

        let mut config = CallMediaConfig::production(Some(cookie.clone()));
        config.relay_only = self.relay_only;
        config.local_video = local_video;
        config.local_audio = local_audio;

        let spawned = {
            let _guard = call_runtime().enter();
            CallMediaSession::spawn(config)
        };
        let mut session = match spawned {
            Ok(session) => session,
            Err(error) => return self.fail(&error.to_string(), cx),
        };

        let mut state_rx = session.subscribe();
        let mut events_rx = session.take_events();
        let mut remote_videos_rx = session.subscribe_remote_videos();
        let mut remote_audio_rx = session.take_remote_audio();
        let sink = session.frame_sink();
        let audio_sink = session.audio_sink();

        if let Err(error) = session.join(room_id, password) {
            return self.fail(&error.to_string(), cx);
        }
        if local_audio {
            let _ = session.set_microphone_muted(microphone_muted);
        }

        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.snapshot = CallSnapshot::default();
        self.remote_previews.clear();
        self.local_video = local_video;
        self.local_audio = local_audio;
        self.microphone_muted = microphone_muted;
        self.error = None;
        self.session_cookie = Some(cookie);
        self.active_account = Some(account);
        self.session = Some(session);

        if let Some(audio) = &audio {
            audio.update(cx, |service, cx| service.start_playback(cx));
        }

        if let Some(mut audio_rx) = remote_audio_rx.take() {
            let audio_handle = audio.clone();
            let remote_audio_task = cx.spawn(async move |_this, cx| {
                while let Some(mut frame) = audio_rx.recv().await {
                    // If the UI fell behind (for example during a device
                    // change), drop stale frames so playout latency cannot
                    // accumulate into a permanent delay.
                    while let Ok(newer) = audio_rx.try_recv() {
                        frame = newer;
                    }
                    if let Some(audio) = &audio_handle {
                        audio.update(cx, |service, cx| service.push_remote_audio(frame, cx));
                    }
                }
            });
            self.remote_audio_task = Some(remote_audio_task);
        }

        let state_task = cx.spawn(async move |this, cx| {
            loop {
                match state_rx.changed().await {
                    Ok(()) => {
                        let snapshot = state_rx.borrow_and_update().clone();
                        let updated = this.update(cx, |service, cx| {
                            if service.generation != generation {
                                return;
                            }
                            if service.snapshot != snapshot {
                                service.snapshot = snapshot;
                                cx.notify();
                            }
                        });
                        if updated.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        self.state_task = Some(state_task);

        let events_task = cx.spawn(async move |this, cx| {
            while let Some(event) = events_rx.recv().await {
                let updated = this.update(cx, |service, cx| {
                    if service.generation != generation {
                        return;
                    }
                    service.handle_event(event, cx);
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        self.events_task = Some(events_task);

        let remote_videos_task = cx.spawn(async move |this, cx| {
            let mut converted: BTreeMap<String, Arc<VideoFrame>> = BTreeMap::new();
            loop {
                if remote_videos_rx.changed().await.is_err() {
                    break;
                }
                let current = remote_videos_rx.borrow_and_update().clone();
                let changed: Vec<(String, Arc<VideoFrame>)> = current
                    .iter()
                    .filter(|(user_id, frame)| {
                        converted
                            .get(*user_id)
                            .is_none_or(|previous| !Arc::ptr_eq(previous, frame))
                    })
                    .map(|(user_id, frame)| (user_id.clone(), Arc::clone(frame)))
                    .collect();
                let removed: Vec<String> = converted
                    .keys()
                    .filter(|user_id| !current.contains_key(*user_id))
                    .cloned()
                    .collect();
                if changed.is_empty() && removed.is_empty() {
                    continue;
                }
                converted = current;
                let images = cx
                    .background_spawn(async move {
                        changed
                            .into_iter()
                            .filter_map(|(user_id, frame)| {
                                preview_image_from_frame(&frame)
                                    .ok()
                                    .map(|image| (user_id, image))
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                let updated = this.update(cx, |service, cx| {
                    if service.generation != generation {
                        return;
                    }
                    for user_id in removed {
                        service.remote_previews.remove(&user_id);
                    }
                    for (user_id, image) in images {
                        service.remote_previews.insert(user_id, image);
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        self.remote_videos_task = Some(remote_videos_task);

        if let (Some(mut frames_rx), Some(sink)) = (frames_rx, sink) {
            let frames_task = cx.spawn(async move |_this, _cx| loop {
                match frames_rx.recv().await {
                    Ok(frame) => {
                        let _ = sink.try_push(frame);
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            });
            self.frames_task = Some(frames_task);
        }
        if let (Some(mut audio_rx), Some(audio_sink)) = (audio_frames_rx, audio_sink) {
            let audio_frames_task = cx.spawn(async move |_this, _cx| loop {
                match audio_rx.recv().await {
                    Ok(frame) => {
                        let _ = audio_sink.try_push(frame);
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            });
            self.audio_frames_task = Some(audio_frames_task);
        }
        cx.notify();
        Ok(())
    }

    /// Mirrors the shared camera capture state into the active call so a
    /// camera started after joining adds a local track and renegotiates.
    pub fn set_local_video(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.local_video == active {
            return;
        }
        self.local_video = active;
        if let Some(session) = &self.session {
            if let Err(error) = session.set_local_video(active) {
                self.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    /// Mirrors microphone capture state into the active call so starting or
    /// stopping the microphone after joining adds a track and renegotiates.
    pub fn set_local_audio(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.local_audio == active {
            return;
        }
        self.local_audio = active;
        if let Some(session) = &self.session
            && let Err(error) = session.set_local_audio(active)
        {
            self.error = Some(error.to_string());
            cx.notify();
        }
    }

    /// Mirrors microphone mute state into the active call. Mute keeps the
    /// capture device and audio track active while sending silent Opus frames.
    pub fn set_microphone_muted(&mut self, muted: bool, cx: &mut Context<Self>) {
        if self.microphone_muted == muted {
            return;
        }
        self.microphone_muted = muted;
        if let Some(session) = &self.session
            && let Err(error) = session.set_microphone_muted(muted)
        {
            self.error = Some(error.to_string());
            cx.notify();
        }
    }

    /// Sends a chat message in the active call. Chat errors are non-fatal and
    /// returned to the caller so the view can show them without ending the call.
    pub fn send_chat(&mut self, text: impl Into<String>) -> Result<(), String> {
        let Some(session) = &self.session else {
            return Err("Join a room before sending chat messages.".to_string());
        };
        session.send_chat(text).map_err(|error| error.to_string())
    }

    /// Leaves the active call and releases the camera/encoder/session resources.
    pub fn leave(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.session.take() {
            let _ = session.leave();
        }
        self.state_task = None;
        self.events_task = None;
        self.frames_task = None;
        self.audio_frames_task = None;
        self.remote_videos_task = None;
        self.remote_audio_task = None;
        self.local_audio = false;
        self.microphone_muted = false;
        self.stop_audio_playback(cx);
        self.generation = self.generation.wrapping_add(1);
        self.active_account = None;
        self.session_cookie = None;
        self.snapshot = CallSnapshot::default();
        self.remote_previews.clear();
        self.error = None;
        cx.notify();
    }

    fn stop_audio_playback(&self, cx: &mut Context<Self>) {
        if let Some(audio) = controller::audio_service(cx) {
            audio.update(cx, |service, cx| service.stop_playback(cx));
        }
    }

    fn fail(&mut self, message: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let message = message.to_string();
        self.error = Some(message.clone());
        cx.notify();
        Err(message)
    }

    fn handle_event(&mut self, event: CallEvent, cx: &mut Context<Self>) {
        match event {
            CallEvent::Room(RoomEvent::Error(error)) => {
                self.error = Some(error.to_string());
                cx.notify();
            }
            CallEvent::Room(RoomEvent::ConnectionState(ConnectionState::Connected)) => {
                if self.error.is_some() {
                    self.error = None;
                }
                cx.notify();
            }
            CallEvent::Room(RoomEvent::Left) => {
                self.snapshot = CallSnapshot::default();
                self.active_account = None;
                self.session_cookie = None;
                self.session = None;
                self.frames_task = None;
                self.audio_frames_task = None;
                self.remote_videos_task = None;
                self.remote_audio_task = None;
                self.local_audio = false;
                self.microphone_muted = false;
                self.remote_previews.clear();
                self.error = None;
                self.stop_audio_playback(cx);
                cx.notify();
            }
            CallEvent::Room(RoomEvent::RoomClosed {
                reason,
                closed_by,
                closed_at,
            }) => {
                self.generation = self.generation.wrapping_add(1);
                self.snapshot.room.connection = ConnectionState::Closed;
                self.snapshot.room.closed_reason = Some(reason);
                self.snapshot.room.closed_by = closed_by;
                self.snapshot.room.closed_at = Some(closed_at);
                self.snapshot.room.self_participant = None;
                self.snapshot.room.participants.clear();
                self.snapshot.room.remote_media.clear();
                self.snapshot.room.chat.clear();
                self.snapshot.peers.clear();
                self.snapshot.relay = false;
                self.snapshot.video_degraded = false;
                self.active_account = None;
                self.session = None;
                self.frames_task = None;
                self.audio_frames_task = None;
                self.remote_videos_task = None;
                self.remote_audio_task = None;
                self.local_audio = false;
                self.microphone_muted = false;
                self.remote_previews.clear();
                self.stop_audio_playback(cx);
                let cookie = self.session_cookie.clone();
                self.session_cookie = None;
                self.load_rooms(cookie, cx);
                cx.notify();
            }
            CallEvent::Notice(notice) => {
                self.snapshot.notice = Some(notice);
                cx.notify();
            }
            CallEvent::MediaError(error) => {
                self.error = Some(error.to_string());
                cx.notify();
            }
            CallEvent::RelayState(_)
            | CallEvent::PeerConnectionState { .. }
            | CallEvent::PeerIceConnectionState { .. }
            | CallEvent::Room(_) => cx.notify(),
        }
    }
}

impl Default for CallService {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for CallService {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            let _ = session.leave();
        }
    }
}

fn account_call_blocked(
    session_active: bool,
    owner_account_id: Option<&str>,
    account_id: Option<&str>,
) -> bool {
    session_active && owner_account_id != account_id
}

#[cfg(test)]
mod tests {
    use super::account_call_blocked;

    #[test]
    fn active_call_blocks_other_accounts_only() {
        assert!(!account_call_blocked(false, Some("a"), Some("b")));
        assert!(!account_call_blocked(true, Some("a"), Some("a")));
        assert!(account_call_blocked(true, Some("a"), Some("b")));
        assert!(account_call_blocked(true, Some("a"), None));
    }
}
