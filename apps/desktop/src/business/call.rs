//! GPUI binding for the single active CallRoom call.
//!
//! `CallService` owns one `CallMediaSession` at a time (Phase M2 single call),
//! bridges its Tokio state/event channels back to the UI thread, and forwards
//! raw camera frames from the shared `MediaService` into the session's VP8
//! encoder. Network, WebRTC and encoding work never run on the UI thread.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use gpui::{AppContext as _, Context, RenderImage, Task};
use tokio::sync::broadcast;

use gollum_call::{
    CallEvent, CallMediaConfig, CallMediaSession, CallSnapshot, ConnectionState, RoomEvent,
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

/// Application-wide CallRoom state shared by all windows.
pub struct CallService {
    relay_only: bool,
    local_video: bool,
    snapshot: CallSnapshot,
    remote_previews: BTreeMap<String, Arc<RenderImage>>,
    error: Option<String>,
    session: Option<CallMediaSession>,
    generation: u64,
    state_task: Option<Task<()>>,
    events_task: Option<Task<()>>,
    frames_task: Option<Task<()>>,
    remote_videos_task: Option<Task<()>>,
}

impl CallService {
    pub fn new() -> Self {
        Self {
            relay_only: false,
            local_video: false,
            snapshot: CallSnapshot::default(),
            remote_previews: BTreeMap::new(),
            error: None,
            session: None,
            generation: 0,
            state_task: None,
            events_task: None,
            frames_task: None,
            remote_videos_task: None,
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

    pub fn connection(&self) -> ConnectionState {
        self.snapshot.room.connection
    }

    /// Joins `room_id` in a single active call. The caller must pass the
    /// account's session cookie; `local_video` is derived from the shared
    /// camera capture state.
    pub fn join(
        &mut self,
        room_id: String,
        password: Option<String>,
        cookie: Option<SessionCookie>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let room_id = room_id.trim().to_string();
        if room_id.is_empty() {
            return self.fail("Room ID cannot be empty.", cx);
        }
        if self.session.is_some() {
            return self.fail("Leave the current call before joining another room.", cx);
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

        let mut config = CallMediaConfig::production(Some(cookie));
        config.relay_only = self.relay_only;
        config.local_video = local_video;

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
        let sink = session.frame_sink();

        if let Err(error) = session.join(room_id, password) {
            return self.fail(&error.to_string(), cx);
        }

        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.snapshot = CallSnapshot::default();
        self.remote_previews.clear();
        self.local_video = local_video;
        self.error = None;
        self.session = Some(session);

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

    /// Leaves the active call and releases the camera/encoder/session resources.
    pub fn leave(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.session.take() {
            let _ = session.leave();
        }
        self.state_task = None;
        self.events_task = None;
        self.frames_task = None;
        self.remote_videos_task = None;
        self.generation = self.generation.wrapping_add(1);
        self.snapshot = CallSnapshot::default();
        self.remote_previews.clear();
        self.error = None;
        cx.notify();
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
                self.session = None;
                self.frames_task = None;
                self.remote_videos_task = None;
                self.remote_previews.clear();
                self.error = None;
                cx.notify();
            }
            CallEvent::Room(RoomEvent::RoomClosed {
                reason,
                closed_by,
                closed_at,
            }) => {
                self.snapshot.room.connection = ConnectionState::Closed;
                self.snapshot.room.closed_reason = Some(reason);
                self.snapshot.room.closed_by = closed_by;
                self.snapshot.room.closed_at = Some(closed_at);
                self.session = None;
                self.frames_task = None;
                self.remote_videos_task = None;
                self.remote_previews.clear();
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
