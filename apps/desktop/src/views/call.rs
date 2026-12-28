use std::collections::BTreeMap;
use std::sync::Arc;

use gpui::{
    Anchor, App, AppContext as _, AnyElement, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ObjectFit, ParentElement, Render, RenderImage, ScrollHandle,
    StatefulInteractiveElement as _, Styled, StyledImage as _, Subscription, Window, div, img, px,
    rgb, rgba,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, Sizable, WindowExt as _,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    popover::Popover,
    radio::{Radio, RadioGroup},
    spinner::Spinner,
    switch::Switch,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;

use gollum_call::gollum_room_protocol::{
    CloseReason, QualityMode, RoomRole, RoomSummary,
};
use gollum_call::{CallSnapshot, ConnectionState, PeerCallSnapshot};

use crate::audio::{AudioService, MicrophoneState};
use crate::call::{CallAccount, CallServiceEvent};
use crate::controller;
use crate::elements::default_avatar;
use crate::media::{CameraDeviceInfo, MediaService, MediaState};

/// Minimum window width at which the chat panel moves beside the video area.
const SIDE_CHAT_MIN_WIDTH: f32 = 1180.0;
const VOLUME_METER_BARS: usize = 5;
/// Speech RMS is typically around 0.05-0.2; boost it so normal speech
/// reaches the top bar instead of only lighting the first one.
const VOLUME_METER_GAIN: f32 = 10.0;

fn volume_meter_level(level: f32) -> usize {
    if !level.is_finite() || level <= 0.0 {
        return 0;
    }
    let normalized = (level * VOLUME_METER_GAIN).clamp(0.0, 1.0);
    ((normalized * VOLUME_METER_BARS as f32).ceil() as usize)
        .clamp(1, VOLUME_METER_BARS)
}

fn render_volume_meter(level: f32, muted: bool) -> AnyElement {
    let lit = if muted { 0 } else { volume_meter_level(level) };
    let inactive = rgba(0x6b728066);
    let active = rgb(0x22c55e);
    let bar_heights = [6.0_f32, 10.0, 14.0, 18.0, 22.0];
    h_flex()
        .items_end()
        .gap_1()
        .children(bar_heights.iter().enumerate().map(|(index, height)| {
            div()
                .w(px(6.0))
                .h(px(*height))
                .rounded(px(3.0))
                .bg(if index < lit { active } else { inactive })
        }))
        .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LobbyForm {
    Create,
    Join,
}

struct LocalMediaViewState {
    devices: Vec<CameraDeviceInfo>,
    selected: Option<String>,
    state: MediaState,
    loading_devices: bool,
    devices_error: Option<String>,
    capture_error: Option<String>,
    mic_state: MicrophoneState,
    mic_muted: bool,
    mic_volume: f32,
    remote_volume: f32,
    mic_error: Option<String>,
    playback_error: Option<String>,
}

fn connection_label(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Idle => "Idle",
        ConnectionState::Joining => "Joining...",
        ConnectionState::Connecting => "Connecting...",
        ConnectionState::Connected => "Connected",
        ConnectionState::Reconnecting => "Reconnecting...",
        ConnectionState::Closed => "Closed",
    }
}

fn format_chat_time(sent_at: &str) -> String {
    // ISO-8601 timestamps like `2026-12-23T01:00:00.000Z`: show HH:MM in UTC.
    sent_at
        .get(11..16)
        .map(|time| format!("{time} UTC"))
        .unwrap_or_else(|| sent_at.to_string())
}

fn format_utc_timestamp(value: &str) -> String {
    match (value.get(0..10), value.get(11..16)) {
        (Some(date), Some(time)) => format!("{date} {time} UTC"),
        _ => value.to_string(),
    }
}

fn admin_badge(is_admin: bool) -> &'static str {
    if is_admin { "admin" } else { "member" }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CallTileId {
    Local,
    Remote(String),
}

impl CallTileId {
    fn key(&self) -> String {
        match self {
            Self::Local => "local".to_string(),
            Self::Remote(user_id) => format!("remote-{user_id}"),
        }
    }
}

#[derive(Clone)]
enum TilePlaceholder {
    Loading(String),
    NoCamera(String),
    Failed(String),
    Off(String),
    Remote { camera_off: bool },
}

#[derive(Clone)]
struct CallTileData {
    id: CallTileId,
    label: String,
    email: Option<String>,
    image: Option<Arc<RenderImage>>,
    placeholder: TilePlaceholder,
    camera_on: bool,
    microphone_on: bool,
}

fn candidate_label(candidate: gollum_call::CandidateType) -> &'static str {
    match candidate {
        gollum_call::CandidateType::Host => "host",
        gollum_call::CandidateType::Srflx => "srflx",
        gollum_call::CandidateType::Prflx => "prflx",
        gollum_call::CandidateType::Relay => "relay",
        gollum_call::CandidateType::Unknown => "unknown",
    }
}

fn render_peer_stats(user_id: &str, peer: &PeerCallSnapshot) -> AnyElement {
    let mut lines = vec![format!(
        "Peer {user_id} · {} · ICE {} · signaling {} · polite {}",
        peer.connection_state,
        peer.ice_connection_state,
        peer.signaling_state,
        peer.polite,
    )];
    if let Some(stats) = &peer.stats {
        if let Some(pair) = &stats.selected_pair {
            lines.push(format!(
                "Selected pair: {} -> {} · relay {} · RTT {:.2} ms · sent {} B · received {} B",
                candidate_label(pair.local_type),
                candidate_label(pair.remote_type),
                pair.relay,
                pair.current_round_trip_time * 1000.0,
                pair.bytes_sent,
                pair.bytes_received,
            ));
        }
        if let Some(video) = &stats.outbound_video {
            lines.push(format!(
                "Outbound video: {} frames · {:.1} fps · {} bytes · {} packets",
                video.frames_sent,
                video.frames_per_second,
                video.bytes_sent,
                video.packets_sent,
            ));
        }
        if let Some(audio) = &stats.outbound_audio {
            lines.push(format!(
                "Outbound audio: {} bytes · {} packets",
                audio.bytes_sent, audio.packets_sent,
            ));
        }
        lines.push(format!(
            "Remote receiver: loss {:.1}% · RTT {:.0} ms",
            stats.remote_fraction_lost * 100.0,
            stats.remote_round_trip_time * 1000.0,
        ));
        lines.push(format!(
            "Transport: {} B sent · {} B received · remote packets {}",
            stats.transport_bytes_sent, stats.transport_bytes_received, peer.remote_packets_received,
        ));
    } else {
        lines.push(format!(
            "Remote packets received: {}",
            peer.remote_packets_received
        ));
    }

    v_flex()
        .gap_1()
        .children(
            lines
                .into_iter()
                .map(|line| div().text_xs().child(line)),
        )
        .into_any_element()
}

/// Calls route: local audio/video preview plus CallRoom room join and status.
pub struct CallView {
    media: Option<Entity<MediaService>>,
    audio: Option<Entity<AudioService>>,
    call: Option<Entity<crate::call::CallService>>,
    room_input: Entity<InputState>,
    password_input: Entity<InputState>,
    chat_input: Entity<InputState>,
    create_name_input: Entity<InputState>,
    create_password_input: Entity<InputState>,
    create_max_participants: u32,
    account: Option<CallAccount>,
    open_lobby_form: Option<LobbyForm>,
    join_error: Option<String>,
    chat_error: Option<String>,
    action_error: Option<String>,
    chat_scroll: ScrollHandle,
    last_chat_len: usize,
    focused_tile: Option<CallTileId>,
    _service_subscription: Option<Subscription>,
    _audio_subscription: Option<Subscription>,
    _call_subscription: Option<Subscription>,
    _release_subscription: Option<Subscription>,
    _input_subscriptions: Vec<Subscription>,
}

impl CallView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let media = controller::media_service(cx);
        let audio = controller::audio_service(cx);
        let call = controller::call_service(cx);
        let account = controller::account_for_window(cx, window).map(|account| CallAccount {
            id: account.id().to_string(),
            email: account.email().to_string(),
        });
        let room_input = cx.new(|cx| InputState::new(window, cx).placeholder("Room ID"));
        let password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Password (optional)")
                .masked(true)
        });
        let chat_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Type a message...")
        });
        let create_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Room name"));
        let create_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional password (4-64 characters)")
                .masked(true)
        });

        let service_subscription = media.as_ref().map(|media| {
            cx.observe(media, |this: &mut Self, media, cx| {
                let active = media.read(cx).is_capture_active();
                if !this.is_blocked(cx)
                    && let Some(call) = this.call.clone()
                {
                    call.update(cx, |service, cx| service.set_local_video(active, cx));
                }
                cx.notify();
            })
        });
        let audio_subscription = audio.as_ref().map(|audio| {
            cx.observe(audio, |this: &mut Self, audio, cx| {
                let (active, muted) = {
                    let service = audio.read(cx);
                    (service.is_capture_active(), service.is_muted())
                };
                if !this.is_blocked(cx)
                    && let Some(call) = this.call.clone()
                {
                    call.update(cx, |service, cx| {
                        service.set_local_audio(active, cx);
                        service.set_microphone_muted(muted, cx);
                    });
                }
                cx.notify();
            })
        });
        let call_subscription = call.as_ref().map(|call| {
            cx.observe(call, |_this: &mut Self, _call, cx| {
                cx.notify();
            })
        });
        let mut input_subscriptions = vec![
            cx.subscribe_in(
                &room_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.join_call(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &password_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.join_call(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &create_name_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.create_room(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &create_password_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.create_room(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &chat_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.send_chat(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            ),
        ];
        if let Some(call) = call.clone() {
            input_subscriptions.push(cx.subscribe_in(
                &call,
                window,
                |this: &mut Self, _, event: &CallServiceEvent, window, cx| match event {
                    CallServiceEvent::RoomCreated {
                        account_id,
                        room_id,
                        password,
                    } => {
                        if this.account_id() != Some(account_id.as_str()) {
                            return;
                        }
                        this.create_name_input.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                        });
                        this.create_password_input.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                        });
                        this.room_input.update(cx, |input, cx| {
                            input.set_value(room_id.clone(), window, cx);
                        });
                        this.password_input.update(cx, |input, cx| {
                            input.set_value(password.clone().unwrap_or_default(), window, cx);
                        });
                        this.action_error = None;
                        this.join_call(window, cx);
                    }
                },
            ));
        }
        let release_subscription = Some(cx.on_release(|view: &mut Self, cx: &mut App| {
            if view.is_blocked(cx) {
                return;
            }
            if let Some(media) = view.media.clone() {
                media.update(cx, |service, cx| service.release_preview(cx));
            }
            if let Some(call) = view.call.clone() {
                call.update(cx, |service, cx| service.leave(cx));
            }
            if let Some(audio) = view.audio.clone() {
                audio.update(cx, |service, cx| service.release(cx));
            }
        }));

        if let Some(media) = &media {
            media.update(cx, |service, cx| service.ensure_devices_loaded(cx));
        }
        if let Some(call) = &call {
            let cookie = controller::account_cookie_for_window(cx, window);
            call.update(cx, |service, cx| service.load_rooms(cookie, cx));
        }

        Self {
            media,
            audio,
            call,
            room_input,
            password_input,
            chat_input,
            create_name_input,
            create_password_input,
            create_max_participants: 4,
            account,
            open_lobby_form: None,
            join_error: None,
            chat_error: None,
            action_error: None,
            chat_scroll: ScrollHandle::new(),
            last_chat_len: 0,
            focused_tile: None,
            _service_subscription: service_subscription,
            _audio_subscription: audio_subscription,
            _call_subscription: call_subscription,
            _release_subscription: release_subscription,
            _input_subscriptions: input_subscriptions,
        }
    }

    fn account_id(&self) -> Option<&str> {
        self.account.as_ref().map(|account| account.id.as_str())
    }

    fn is_blocked(&self, cx: &App) -> bool {
        self.call
            .as_ref()
            .is_some_and(|call| call.read(cx).is_blocked_for(self.account_id()))
    }

    fn start_camera(&mut self, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        if let Some(media) = &self.media {
            media.update(cx, |service, cx| service.start_camera(cx));
        }
    }

    fn stop_camera(&mut self, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        if let Some(media) = &self.media {
            media.update(cx, |service, cx| service.stop_camera(cx));
        }
    }

    fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        if let Some(media) = &self.media {
            media.update(cx, |service, cx| service.refresh_devices(cx));
        }
    }

    fn start_microphone(&mut self, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        if let Some(audio) = &self.audio {
            audio.update(cx, |service, cx| service.start_microphone(cx));
        }
    }

    fn stop_microphone(&mut self, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        if let Some(audio) = &self.audio {
            audio.update(cx, |service, cx| service.stop_microphone(cx));
        }
    }

    fn set_microphone_muted(&mut self, muted: bool, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        if let Some(audio) = &self.audio {
            audio.update(cx, |service, cx| service.set_muted(muted, cx));
        }
    }

    fn select_device(&mut self, device_id: String, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        if let Some(media) = &self.media {
            media.update(cx, |service, cx| service.select_device(device_id, cx));
        }
    }

    fn join_call(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        let Some(call) = self.call.clone() else {
            self.join_error = Some("Call service is unavailable.".to_string());
            cx.notify();
            return;
        };
        let room_id = self.room_input.read(cx).value().trim().to_string();
        let password = self.password_input.read(cx).value().to_string();
        let cookie = controller::account_cookie_for_window(cx, window);
        let account = self.account.clone();
        let result = call.update(cx, |service, cx| {
            service.join(room_id, Some(password), account, cookie, cx)
        });
        match result {
            Ok(()) => {
                self.open_lobby_form = None;
                self.join_error = None;
                self.chat_error = None;
                self.action_error = None;
                self.focused_tile = None;
                self.last_chat_len = 0;
                self.password_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                cx.notify();
            }
            Err(message) => {
                self.open_lobby_form = Some(LobbyForm::Join);
                self.join_error = Some(message);
                cx.notify();
            }
        }
    }

    fn leave_call(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        if let Some(call) = self.call.clone() {
            call.update(cx, |service, cx| service.leave(cx));
        }
        self.open_lobby_form = None;
        self.join_error = None;
        self.chat_error = None;
        self.action_error = None;
        self.focused_tile = None;
        self.last_chat_len = 0;
        let cookie = controller::account_cookie_for_window(cx, window);
        if let Some(call) = self.call.clone() {
            call.update(cx, |service, cx| service.load_rooms(cookie, cx));
        }
        cx.notify();
    }

    fn load_rooms(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(call) = self.call.clone() else {
            return;
        };
        let cookie = controller::account_cookie_for_window(cx, window);
        call.update(cx, |service, cx| service.load_rooms(cookie, cx));
        cx.notify();
    }

    fn create_room(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        let Some(call) = self.call.clone() else {
            return;
        };
        let name = self.create_name_input.read(cx).value().to_string();
        let password = self.create_password_input.read(cx).value().to_string();
        let max_participants = self.create_max_participants;
        let cookie = controller::account_cookie_for_window(cx, window);
        let account = self.account.clone();
        let result = call.update(cx, |service, cx| {
            service.create_room(name, max_participants, Some(password), account, cookie, cx)
        });
        if result.is_ok() {
            cx.notify();
        }
    }

    fn join_room_from_list(
        &mut self,
        room: RoomSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_blocked(cx) {
            return;
        }
        self.room_input.update(cx, |input, cx| {
            input.set_value(room.id.clone(), window, cx);
        });
        if room.has_password {
            if self.password_input.read(cx).value().trim().is_empty() {
                self.open_lobby_form = Some(LobbyForm::Join);
                self.join_error = Some("Enter the room password, then click Join room.".to_string());
                self.password_input
                    .update(cx, |input, cx| input.focus(window, cx));
                cx.notify();
                return;
            }
        } else {
            self.password_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.join_call(window, cx);
    }

    fn make_admin(&mut self, user_id: String, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        let Some(call) = self.call.clone() else {
            self.action_error = Some("Call service is unavailable.".to_string());
            cx.notify();
            return;
        };
        match call.update(cx, |service, _| service.set_admin(user_id)) {
            Ok(()) => {
                self.action_error = None;
                cx.notify();
            }
            Err(message) => {
                self.action_error = Some(message);
                cx.notify();
            }
        }
    }

    fn confirm_close_room(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        let view = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            alert
                .title("Close room")
                .description(
                    "This will end the call for everyone in the room. This action cannot be undone.",
                )
                .ok_text("Close room")
                .cancel_text("Cancel")
                .show_cancel(true)
                .on_ok(move |_, _window, cx| {
                    if let Some(view) = view.upgrade() {
                        view.update(cx, |view, cx| {
                            view.close_room_now(cx);
                        });
                    }
                    true
                })
        });
    }

    fn close_room_now(&mut self, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        let Some(call) = self.call.clone() else {
            self.action_error = Some("Call service is unavailable.".to_string());
            cx.notify();
            return;
        };
        match call.update(cx, |service, _| service.close_room()) {
            Ok(()) => {
                self.action_error = None;
                cx.notify();
            }
            Err(message) => {
                self.action_error = Some(message);
                cx.notify();
            }
        }
    }

    fn send_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        let text = self.chat_input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let Some(call) = self.call.clone() else {
            self.chat_error = Some("Call service is unavailable.".to_string());
            cx.notify();
            return;
        };
        let result = call.update(cx, |service, _| service.send_chat(text));
        match result {
            Ok(()) => {
                self.chat_error = None;
                self.chat_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                cx.notify();
            }
            Err(message) => {
                self.chat_error = Some(message);
                cx.notify();
            }
        }
    }

    fn toggle_spotlight(&mut self, id: CallTileId, cx: &mut Context<Self>) {
        if self.focused_tile.as_ref() == Some(&id) {
            self.focused_tile = None;
        } else {
            self.focused_tile = Some(id);
        }
        cx.notify();
    }

    fn set_relay_only(&mut self, relay_only: bool, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        if let Some(call) = self.call.clone() {
            call.update(cx, |service, cx| service.set_relay_only(relay_only, cx));
        }
    }

    fn toggle_lobby_form(&mut self, form: LobbyForm, cx: &mut Context<Self>) {
        if self.is_blocked(cx) {
            return;
        }
        self.open_lobby_form = if self.open_lobby_form == Some(form) {
            None
        } else {
            Some(form)
        };
        if self.open_lobby_form == Some(LobbyForm::Join) {
            self.join_error = None;
        }
        cx.notify();
    }

    fn render_blocked(&self, active_email: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        div()
            .id("calls-page")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .p_6()
                    .gap_4()
                    .child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .child(
                                div()
                                    .text_2xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Calls"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(muted)
                                    .child("Local camera preview and CallRoom video calls."),
                            ),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .gap_3()
                            .p_5()
                            .rounded(cx.theme().radius_lg)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().muted)
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(IconName::Info)
                                            .with_size(px(18.0))
                                            .text_color(muted),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child("Calls are active in another account"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(muted)
                                    .child(
                                        "Only one account can use calls at a time. Leave the active call in the other account window before starting or joining a call here.",
                                    ),
                            )
                            .when_some(active_email.map(str::to_string), |this, email| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(format!("Active call account: {email}")),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_lobby(
        &self,
        rooms: &[RoomSummary],
        loading: bool,
        rooms_error: Option<String>,
        open_form: Option<LobbyForm>,
        relay_only: bool,
        creating: bool,
        create_error: Option<String>,
        join_error: Option<String>,
        call_error: Option<String>,
        closed_notice: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let room_rows: Vec<AnyElement> = rooms
            .iter()
            .map(|room| {
                let room_for_click = room.clone();
                let password_hint = if room.has_password {
                    " · Password"
                } else {
                    ""
                };
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .p_3()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().background)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(room.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format!(
                                        "{} · {}/{} · {}{}",
                                        room.creator_email
                                            .as_deref()
                                            .unwrap_or(&room.created_by),
                                        room.participant_count,
                                        room.max_participants,
                                        format_utc_timestamp(&room.created_at),
                                        password_hint,
                                    )),
                            ),
                    )
                    .child(
                        Button::new(format!("call-room-join-{}", room.id))
                            .primary()
                            .label("Join")
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.join_room_from_list(room_for_click.clone(), window, cx);
                            })),
                    )
                    .into_any_element()
            })
            .collect();

        let create_active = open_form == Some(LobbyForm::Create);
        let join_active = open_form == Some(LobbyForm::Join);
        let create_button = if create_active {
            Button::new("call-lobby-create").primary().label("Create room")
        } else {
            Button::new("call-lobby-create")
                .secondary()
                .label("Create room")
        }
        .on_click(cx.listener(|view, _, _, cx| {
            view.toggle_lobby_form(LobbyForm::Create, cx);
        }));
        let join_button = if join_active {
            Button::new("call-lobby-join").primary().label("Join room")
        } else {
            Button::new("call-lobby-join")
                .secondary()
                .label("Join room")
        }
        .on_click(cx.listener(|view, _, _, cx| {
            view.toggle_lobby_form(LobbyForm::Join, cx);
        }));
        let form_card = match open_form {
            Some(LobbyForm::Create) => Some(self.render_create_room_form(creating, create_error, cx)),
            Some(LobbyForm::Join) => Some(self.render_join_room_form(relay_only, join_error, cx)),
            None => None,
        };

        v_flex()
            .w_full()
            .gap_3()
            .p_4()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Lobby"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Join an active room or create a new one."),
                            ),
                    )
                    .child(h_flex().items_center().gap_2().child(create_button).child(join_button)),
            )
            .when_some(closed_notice, |this, notice| {
                this.child(div().text_xs().text_color(muted).child(notice))
            })
            .when_some(call_error, |this, message| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(message),
                )
            })
            .when_some(form_card, |this, card| this.child(card))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Active rooms"),
                    )
                    .child(
                        Button::new("call-rooms-refresh")
                            .ghost()
                            .icon(IconName::RefreshCw)
                            .label("Refresh")
                            .loading(loading)
                            .disabled(loading)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.load_rooms(window, cx);
                            })),
                    ),
            )
            .when_some(rooms_error, |this, message| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(message),
                )
            })
            .when(loading && rooms.is_empty(), |this| {
                this.child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(Spinner::new())
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child("Loading rooms..."),
                        ),
                )
            })
            .when(!loading && rooms.is_empty(), |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("No active rooms yet. Use Create room to start one."),
                )
            })
            .when(!rooms.is_empty(), |this| {
                this.child(v_flex().w_full().gap_2().children(room_rows))
            })
            .into_any_element()
    }

    fn render_create_room_form(
        &self,
        creating: bool,
        create_error: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let weak_view = cx.entity().downgrade();
        let capacities = [("2", 2u32), ("3", 3u32), ("4", 4u32)];
        let selected_capacity = (self.create_max_participants.clamp(2, 4) - 2) as usize;

        v_flex()
            .w_full()
            .gap_3()
            .p_4()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Create a room"),
                    )
                    .child(
                        Button::new("call-create-form-close")
                            .ghost()
                            .label("Close")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.toggle_lobby_form(LobbyForm::Create, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(
                        Input::new(&self.create_name_input)
                            .w(px(240.0))
                            .disabled(creating),
                    )
                    .child(
                        Input::new(&self.create_password_input)
                            .w(px(240.0))
                            .disabled(creating),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Max participants"),
                    )
                    .child(
                        RadioGroup::horizontal("call-create-capacity")
                            .selected_index(Some(selected_capacity))
                            .children(capacities.iter().map(|(label, value)| {
                                Radio::new(format!("call-create-capacity-{value}")).label(*label)
                            }))
                            .on_change(move |index, _window, cx| {
                                let Some(view) = weak_view.upgrade() else {
                                    return;
                                };
                                view.update(cx, |view, cx| {
                                    view.create_max_participants = (*index as u32 + 2).clamp(2, 4);
                                    cx.notify();
                                });
                            }),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(
                        Button::new("call-create-room")
                            .primary()
                            .label(if creating {
                                "Creating..."
                            } else {
                                "Create room"
                            })
                            .loading(creating)
                            .disabled(creating)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.create_room(window, cx);
                            })),
                    )
                    .when_some(create_error, |this, message| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().danger)
                                .child(message),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_join_room_form(
        &self,
        relay_only: bool,
        join_error: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .w_full()
            .gap_3()
            .p_4()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Join a room"),
                    )
                    .child(
                        Button::new("call-join-form-close")
                            .ghost()
                            .label("Close")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.toggle_lobby_form(LobbyForm::Join, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(Input::new(&self.room_input).w(px(240.0)))
                    .child(Input::new(&self.password_input).w(px(220.0)))
                    .child(
                        Switch::new("call-relay-only")
                            .checked(relay_only)
                            .label("Relay only")
                            .on_click(cx.listener(|view, checked: &bool, _, cx| {
                                view.set_relay_only(*checked, cx);
                            })),
                    )
                    .child(
                        Button::new("call-join")
                            .primary()
                            .label("Join room")
                            .on_click(cx.listener(|view, _, window, cx| view.join_call(window, cx))),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("You can start the camera and microphone from your video tile after joining."),
            )
            .when_some(join_error, |this, message| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(message),
                )
            })
            .into_any_element()
    }

    fn render_camera_selector(
        &self,
        devices: &[crate::media::CameraDeviceInfo],
        selected: Option<&str>,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected_name = selected
            .and_then(|id| devices.iter().find(|device| device.id == id))
            .map(|device| device.name.clone())
            .unwrap_or_else(|| "Select camera".to_string());
        let view = cx.entity().downgrade();
        let devices_for_menu = devices.to_vec();
        let selected_for_menu = selected.map(str::to_string);

        Button::new("call-camera-select")
            .secondary()
            .label(format!("Camera: {selected_name}"))
            .disabled(disabled)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                let mut menu = menu
                    .accessibility_label("Camera devices")
                    .min_w(px(240.0));
                if devices_for_menu.is_empty() {
                    return menu.item(PopupMenuItem::new("No cameras found").disabled(true));
                }
                for device in &devices_for_menu {
                    let device_id = device.id.clone();
                    let checked = selected_for_menu.as_deref() == Some(device_id.as_str());
                    let click_view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(device.name.clone())
                            .checked(checked)
                            .on_click(move |_, _window, cx| {
                                if let Some(view) = click_view.upgrade() {
                                    let device_id = device_id.clone();
                                    view.update(cx, |view, cx| {
                                        view.select_device(device_id, cx);
                                    });
                                }
                            }),
                    );
                }
                menu
            })
    }

    fn render_capture_controls(
        &self,
        devices: &[CameraDeviceInfo],
        selected: Option<&str>,
        state: &MediaState,
        loading_devices: bool,
        capture_error: Option<&str>,
        devices_error: Option<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_running = matches!(state, MediaState::Running);
        let is_starting = matches!(state, MediaState::Starting);
        let can_select = !is_running && !is_starting && !devices.is_empty();
        let can_start = !is_running && !is_starting && !loading_devices;

        let camera_button = if is_running {
            Button::new("call-camera-stop")
                .secondary()
                .label("Stop camera")
                .on_click(cx.listener(|view, _, _, cx| view.stop_camera(cx)))
        } else if is_starting {
            Button::new("call-camera-start")
                .primary()
                .label("Starting...")
                .loading(true)
                .disabled(true)
                .on_click(cx.listener(|view, _, _, cx| view.start_camera(cx)))
        } else if matches!(state, MediaState::Failed) {
            Button::new("call-camera-start")
                .primary()
                .label("Retry camera")
                .disabled(!can_start)
                .on_click(cx.listener(|view, _, _, cx| view.start_camera(cx)))
        } else {
            Button::new("call-camera-start")
                .primary()
                .label("Start camera")
                .disabled(!can_start)
                .on_click(cx.listener(|view, _, _, cx| view.start_camera(cx)))
        };

        let muted = cx.theme().muted_foreground;
        v_flex()
            .w(px(300.0))
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(self.render_camera_selector(devices, selected, !can_select, cx))
                    .child(camera_button)
                    .child(
                        Button::new("call-camera-refresh")
                            .ghost()
                            .icon(IconName::RefreshCw)
                            .label("Refresh")
                            .loading(loading_devices)
                            .disabled(loading_devices || is_starting || is_running)
                            .on_click(cx.listener(|view, _, _, cx| view.refresh_devices(cx))),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("The preview stays on the latest frame, so a slow UI never accumulates old frames."),
            )
            .when_some(devices_error, |this, message| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(format!("Camera list error: {message}")),
                )
            })
            .when_some(capture_error, |this, message| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(format!("Camera error: {message}")),
                )
            })
    }

    fn render_microphone_controls(
        &self,
        state: MicrophoneState,
        muted: bool,
        volume: f32,
        remote_volume: f32,
        mic_error: Option<String>,
        playback_error: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_running = matches!(state, MicrophoneState::Running);
        let is_starting = matches!(state, MicrophoneState::Starting);
        let can_toggle_mute = is_running || is_starting;

        let mic_button = if is_running {
            Button::new("call-mic-stop")
                .secondary()
                .label("Stop microphone")
                .on_click(cx.listener(|view, _, _, cx| view.stop_microphone(cx)))
        } else if is_starting {
            Button::new("call-mic-start")
                .primary()
                .label("Starting...")
                .loading(true)
                .disabled(true)
                .on_click(cx.listener(|view, _, _, cx| view.start_microphone(cx)))
        } else if matches!(state, MicrophoneState::Failed) {
            Button::new("call-mic-start")
                .primary()
                .label("Retry microphone")
                .on_click(cx.listener(|view, _, _, cx| view.start_microphone(cx)))
        } else {
            Button::new("call-mic-start")
                .primary()
                .label("Start microphone")
                .on_click(cx.listener(|view, _, _, cx| view.start_microphone(cx)))
        };

        let muted_color = cx.theme().muted_foreground;

        v_flex()
            .w(px(300.0))
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(mic_button)
                    .child(
                        Switch::new("call-mic-mute")
                            .checked(muted)
                            .label("Mute microphone")
                            .disabled(!can_toggle_mute)
                            .on_click(cx.listener(|view, checked: &bool, _, cx| {
                                view.set_microphone_muted(*checked, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_color)
                                    .child("Microphone level"),
                            )
                            .child(render_volume_meter(volume, muted)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_color)
                            .child(format!("Remote audio: {:.0}%", remote_volume * 100.0)),
                    ),
            )
            .when_some(mic_error, |this, message| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(format!("Microphone error: {message}")),
                )
            })
            .when_some(playback_error, |this, message| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(format!("Audio playback is unavailable: {message}")),
                )
            })
    }

    fn render_local_media_bar(
        &self,
        media: &LocalMediaViewState,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let camera_running = matches!(media.state, MediaState::Running);
        let camera_icon = if camera_running {
            IconName::Camera
        } else {
            IconName::CameraOff
        };
        let camera_button = if compact {
            Button::new("call-camera-popover-trigger")
                .secondary()
                .small()
                .icon(camera_icon)
        } else {
            Button::new("call-camera-popover-trigger")
                .secondary()
                .small()
                .icon(camera_icon)
                .label("Camera")
        };
        let camera_popover = Popover::new("call-camera-popover")
            .anchor(Anchor::TopLeft)
            .arrow(true)
            .trigger(camera_button)
            .child(self.render_capture_controls(
                media.devices.as_slice(),
                media.selected.as_deref(),
                &media.state,
                media.loading_devices,
                media.capture_error.as_deref(),
                media.devices_error.as_deref(),
                cx,
            ));

        let mic_running = matches!(media.mic_state, MicrophoneState::Running);
        let mic_icon = if mic_running && !media.mic_muted {
            IconName::Mic
        } else {
            IconName::MicOff
        };
        let mic_button = if compact {
            Button::new("call-mic-popover-trigger")
                .secondary()
                .small()
                .icon(mic_icon)
        } else {
            Button::new("call-mic-popover-trigger")
                .secondary()
                .small()
                .icon(mic_icon)
                .label("Microphone")
        };
        let mic_popover = Popover::new("call-mic-popover")
            .anchor(Anchor::TopLeft)
            .arrow(true)
            .trigger(mic_button)
            .child(self.render_microphone_controls(
                media.mic_state,
                media.mic_muted,
                media.mic_volume,
                media.remote_volume,
                media.mic_error.clone(),
                media.playback_error.clone(),
                cx,
            ));

        h_flex()
            .w_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(camera_popover)
            .child(mic_popover)
            .into_any_element()
    }

    fn render_room_info(
        &self,
        snapshot: &CallSnapshot,
        is_admin: bool,
        capture_line: Option<String>,
        action_error: Option<String>,
        call_error: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let view = cx.entity().downgrade();
        let self_id = snapshot
            .room
            .self_participant
            .as_ref()
            .map(|participant| participant.user_id.clone());
        let is_admin_self = snapshot
            .room
            .self_participant
            .as_ref()
            .is_some_and(|participant| participant.role == RoomRole::Admin);
        let room = snapshot.room.room.as_ref();
        let room_title = room
            .map(|room| room.name.clone())
            .unwrap_or_else(|| "Room".to_string());
        let creator = room
            .and_then(|room| room.creator_email.clone())
            .or_else(|| room.map(|room| room.created_by.clone()));
        let created = room.map(|room| format_utc_timestamp(&room.created_at));
        let capacity = room.map(|room| {
            let count = if snapshot.room.participants.is_empty() {
                room.participant_count
            } else {
                snapshot.room.participants.len() as u32
            };
            format!("{count}/{}", room.max_participants)
        });
        let room_id = room.map(|room| room.id.clone());
        let reconnect_line = (snapshot.room.connection == ConnectionState::Reconnecting).then(|| {
            format!(
                "Reconnecting to the room (attempt {})...",
                snapshot.room.reconnect_attempt.max(1)
            )
        });
        let quality_line = snapshot.room.quality.as_ref().map(|policy| {
            let mode = match policy.mode {
                QualityMode::Forced => "forced",
                QualityMode::Adaptive => "adaptive",
            };
            format!(
                "Quality policy: {mode} {} (relay {}/{}) · effective {}p",
                policy.max_resolution.as_str(),
                policy.relay_count,
                policy.max_participants,
                snapshot.video_resolution_limit,
            )
        });
        let participant_rows: Vec<AnyElement> = snapshot
            .room
            .participants
            .iter()
            .map(|participant| {
                let is_self = self_id.as_deref() == Some(participant.user_id.as_str());
                let mut row = h_flex().items_center().gap_2().child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(format!(
                            "{}{} · {}{}",
                            participant.email,
                            if is_self { " (you)" } else { "" },
                            admin_badge(participant.role == RoomRole::Admin),
                            if participant.online {
                                ""
                            } else {
                                " · offline"
                            },
                        )),
                );
                if is_admin_self && !is_self && participant.role != RoomRole::Admin {
                    let user_id = participant.user_id.clone();
                    let view = view.clone();
                    row = row.child(
                        Button::new(format!("call-make-admin-{}", participant.user_id))
                            .ghost()
                            .label("Make admin")
                            .on_click(move |_, _, cx| {
                                if let Some(view) = view.upgrade() {
                                    view.update(cx, |view, cx| {
                                        view.make_admin(user_id.clone(), cx);
                                    });
                                }
                            }),
                    );
                }
                row.into_any_element()
            })
            .collect();

        let mut detail_lines: Vec<AnyElement> = vec![div()
            .text_xs()
            .text_color(muted)
            .child(format!(
                "Connection: {} · Relay: {}",
                connection_label(snapshot.room.connection),
                if snapshot.relay { "on" } else { "off" }
            ))
            .into_any_element()];
        if let Some(creator) = creator {
            detail_lines.push(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("Creator: {creator}"))
                    .into_any_element(),
            );
        }
        if let Some(created) = created {
            detail_lines.push(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("Created: {created}"))
                    .into_any_element(),
            );
        }
        if let Some(capacity) = capacity.clone() {
            detail_lines.push(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("Participants: {capacity}"))
                    .into_any_element(),
            );
        }

        let info_content = v_flex()
            .w(px(320.0))
            .gap_2()
            .children(detail_lines)
            .when_some(reconnect_line, |this, line| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().warning)
                        .child(line),
                )
            })
            .when_some(quality_line, |this, line| {
                this.child(div().text_xs().text_color(muted).child(line))
            })
            .when_some(snapshot.notice.clone(), |this, notice| {
                this.child(div().text_xs().text_color(muted).child(notice))
            })
            .when(snapshot.video_degraded, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("Video quality is reduced to keep audio reliable under limited bandwidth."),
                )
            })
            .when_some(action_error, |this, message| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(message),
                )
            })
            .when_some(call_error, |this, message| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(message),
                )
            })
            .when(!participant_rows.is_empty(), |this| {
                this.child(
                    v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child("Members"))
                        .children(participant_rows),
                )
            })
            .into_any_element();

        let peer_rows: Vec<AnyElement> = snapshot
            .peers
            .iter()
            .map(|(user_id, peer)| render_peer_stats(user_id, peer))
            .collect();
        let debug_content = v_flex()
            .w(px(380.0))
            .gap_2()
            .when_some(capture_line, |this, line| {
                this.child(div().text_xs().text_color(muted).child(line))
            })
            .when(peer_rows.is_empty(), |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("No peer statistics yet."),
                )
            })
            .when(!peer_rows.is_empty(), |this| {
                this.child(
                    div()
                        .id("call-debug-scroll")
                        .w_full()
                        .max_h(px(240.0))
                        .overflow_y_scroll()
                        .child(v_flex().gap_2().children(peer_rows)),
                )
            })
            .into_any_element();

        let info_popover = Popover::new("call-room-info-popover")
            .anchor(Anchor::TopRight)
            .arrow(true)
            .trigger(
                Button::new("call-room-info-trigger")
                    .ghost()
                    .small()
                    .icon(IconName::Info),
            )
            .child(info_content);
        let debug_popover = Popover::new("call-debug-popover")
            .anchor(Anchor::TopRight)
            .arrow(true)
            .trigger(
                Button::new("call-debug-trigger")
                    .ghost()
                    .small()
                    .icon(IconName::Bug),
            )
            .child(debug_content);

        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_3()
            .px_4()
            .py_2()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .child(
                h_flex()
                    .flex_1()
                    .min_w(px(0.0))
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(room_title),
                    )
                    .when_some(room_id, |this, id| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(format!("Room ID: {id}")),
                        )
                    })
                    .when_some(capacity, |this, capacity| {
                        this.child(div().text_xs().text_color(muted).child(capacity))
                    }),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(info_popover)
                    .child(debug_popover)
                    .child(
                        Button::new("call-leave")
                            .secondary()
                            .small()
                            .icon(IconName::PhoneOff)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.leave_call(window, cx);
                            })),
                    )
                    .when(is_admin, |this| {
                        this.child(
                            Button::new("call-close-room")
                                .danger()
                                .small()
                                .icon(IconName::SquareX)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.confirm_close_room(window, cx);
                                })),
                        )
                    }),
            )
            .into_any_element()
    }


    fn render_stage(
        &self,
        snapshot: &CallSnapshot,
        remote_previews: &BTreeMap<String, Arc<RenderImage>>,
        local_preview: Option<Arc<RenderImage>>,
        local_media: &LocalMediaViewState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let self_id = snapshot
            .room
            .self_participant
            .as_ref()
            .map(|participant| participant.user_id.clone());

        let local_placeholder = if local_media.loading_devices {
            TilePlaceholder::Loading("Loading cameras...".to_string())
        } else if local_media.devices.is_empty() {
            TilePlaceholder::NoCamera("No camera was found".to_string())
        } else if matches!(local_media.state, MediaState::Starting) {
            TilePlaceholder::Loading("Starting camera...".to_string())
        } else if matches!(local_media.state, MediaState::Failed) {
            TilePlaceholder::Failed("Preview unavailable".to_string())
        } else {
            TilePlaceholder::Off("Camera preview is off".to_string())
        };

        let mut tiles = vec![CallTileData {
            id: CallTileId::Local,
            label: "You".to_string(),
            email: None,
            image: local_preview,
            placeholder: local_placeholder,
            camera_on: matches!(local_media.state, MediaState::Running),
            microphone_on: matches!(local_media.mic_state, MicrophoneState::Running)
                && !local_media.mic_muted,
        }];

        let mut participants: Vec<(String, String)> = Vec::new();
        for participant in &snapshot.room.participants {
            if Some(participant.user_id.as_str()) == self_id.as_deref() {
                continue;
            }
            participants.push((participant.user_id.clone(), participant.email.clone()));
        }
        for user_id in snapshot.peers.keys() {
            if Some(user_id.as_str()) == self_id.as_deref() {
                continue;
            }
            if !participants.iter().any(|(id, _)| id == user_id) {
                participants.push((user_id.clone(), user_id.clone()));
            }
        }
        for (user_id, email) in participants {
            let remote_media = snapshot.room.remote_media.get(&user_id);
            let camera_on = remote_media.is_none_or(|state| state.camera);
            let microphone_on = remote_media.is_none_or(|state| state.microphone);
            let image = if camera_on {
                remote_previews.get(&user_id).cloned()
            } else {
                None
            };
            tiles.push(CallTileData {
                id: CallTileId::Remote(user_id),
                label: email.clone(),
                email: Some(email),
                image,
                placeholder: TilePlaceholder::Remote {
                    camera_off: !camera_on,
                },
                camera_on,
                microphone_on,
            });
        }

        let focused = self
            .focused_tile
            .clone()
            .filter(|id| tiles.iter().any(|tile| &tile.id == id));
        let stage: AnyElement =
            if let Some(focused_id) = focused.as_ref().filter(|_| tiles.len() > 1) {
                let focused_tile = tiles.iter().find(|tile| &tile.id == focused_id);
                let others: Vec<CallTileData> = tiles
                    .iter()
                    .filter(|tile| &tile.id != focused_id)
                    .cloned()
                    .collect();
                if let Some(focused_tile) = focused_tile {
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(self.render_tile(focused_tile, false, true, local_media, cx)),
                        )
                        .child(
                            v_flex()
                                .w(px(150.0))
                                .flex_shrink_0()
                                .gap_2()
                                .children(
                                    others
                                        .iter()
                                        .map(|tile| self.render_tile(tile, true, false, local_media, cx)),
                                ),
                        )
                        .into_any_element()
                } else {
                    div().into_any_element()
                }
            } else {
                let cols: u16 = if tiles.len() <= 1 { 1 } else { 2 };
                div()
                    .w_full()
                    .grid()
                    .grid_cols(cols)
                    .gap_3()
                    .children(
                        tiles
                            .iter()
                            .map(|tile| self.render_tile(tile, false, false, local_media, cx)),
                    )
                    .into_any_element()
            };

        v_flex()
            .w_full()
            .max_w(px(960.0))
            .gap_2()
            .child(stage)
            .into_any_element()
    }

    fn render_tile(
        &self,
        tile: &CallTileData,
        compact: bool,
        focused: bool,
        local_media: &LocalMediaViewState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let icon_size = if compact { 28.0 } else { 48.0 };

        let content: AnyElement = if let Some(image) = tile.image.clone() {
            img(image)
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            let mut placeholder = v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .p_4();
            match &tile.placeholder {
                TilePlaceholder::Loading(text) => {
                    placeholder = placeholder.child(Spinner::new());
                    if !compact {
                        placeholder = placeholder.child(
                            div().text_xs().text_color(muted).child(text.clone()),
                        );
                    }
                }
                TilePlaceholder::NoCamera(text) | TilePlaceholder::Failed(text) => {
                    placeholder = placeholder.child(
                        Icon::new(IconName::CameraOff)
                            .with_size(px(icon_size))
                            .text_color(muted),
                    );
                    if !compact {
                        placeholder = placeholder.child(
                            div().text_xs().text_color(muted).child(text.clone()),
                        );
                    }
                }
                TilePlaceholder::Off(text) => {
                    placeholder = placeholder.child(
                        Icon::new(IconName::Camera)
                            .with_size(px(icon_size))
                            .text_color(muted),
                    );
                    if !compact {
                        placeholder = placeholder.child(
                            div().text_xs().text_color(muted).child(text.clone()),
                        );
                    }
                }
                TilePlaceholder::Remote { camera_off } => {
                    let email = tile.email.as_deref().unwrap_or(&tile.label);
                    placeholder = placeholder.child(default_avatar(email, icon_size));
                    if !compact {
                        placeholder = placeholder.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(if *camera_off {
                                    "Camera off"
                                } else {
                                    "Waiting for video..."
                                }),
                        );
                    }
                }
            }
            placeholder.into_any_element()
        };

        let label_color = rgb(0xffffff);
        let mut label_row = h_flex().w_full().items_center().gap_2().child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(label_color)
                .child(tile.label.clone()),
        );
        if !tile.microphone_on {
            label_row = label_row.child(
                Icon::new(IconName::MicOff)
                    .with_size(px(14.0))
                    .text_color(label_color),
            );
        }
        if !tile.camera_on {
            label_row = label_row.child(
                Icon::new(IconName::VideoOff)
                    .with_size(px(14.0))
                    .text_color(label_color),
            );
        }

        let tile_id = tile.id.clone();
        let is_local = matches!(tile.id, CallTileId::Local);
        let tile_element = div()
            .id(format!("call-tile-{}", tile.id.key()))
            .w_full()
            .aspect_ratio(4.0 / 3.0)
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(if focused {
                cx.theme().primary
            } else {
                cx.theme().border
            })
            .overflow_hidden()
            .bg(rgb(0x000000))
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, _, cx| {
                view.toggle_spotlight(tile_id.clone(), cx);
            }))
            .child(content)
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .px_2()
                    .py_1()
                    .bg(rgba(0x000000a6))
                    .child(label_row),
            );

        if is_local {
            v_flex()
                .w_full()
                .gap_2()
                .child(tile_element)
                .child(self.render_local_media_bar(local_media, compact, cx))
                .into_any_element()
        } else {
            tile_element.into_any_element()
        }
    }

    fn render_chat(
        &self,
        snapshot: &CallSnapshot,
        connected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let self_id = snapshot
            .room
            .self_participant
            .as_ref()
            .map(|participant| participant.user_id.clone());
        let messages: Vec<AnyElement> = snapshot
            .room
            .chat
            .iter()
            .map(|message| {
                let mine = self_id.as_deref() == Some(message.from_user_id.as_str());
                let sender = if mine {
                    "You".to_string()
                } else {
                    message.from_email.clone()
                };
                let header = h_flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_xs().text_color(muted).child(sender))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format_chat_time(&message.sent_at)),
                    );
                let bubble = div()
                    .max_w(px(520.0))
                    .whitespace_normal()
                    .rounded(cx.theme().radius)
                    .px_3()
                    .py_2()
                    .text_sm()
                    .when(mine, |this| {
                        this.bg(cx.theme().accent)
                            .text_color(cx.theme().accent_foreground)
                    })
                    .when(!mine, |this| {
                        this.bg(cx.theme().background)
                            .border_1()
                            .border_color(cx.theme().border)
                            .text_color(cx.theme().foreground)
                    })
                    .child(message.text.clone());
                v_flex()
                    .w_full()
                    .gap_1()
                    .when(mine, |this| this.items_end())
                    .when(!mine, |this| this.items_start())
                    .child(header)
                    .child(bubble)
                    .into_any_element()
            })
            .collect();

        let input_empty = self.chat_input.read(cx).value().trim().is_empty();
        let can_send = connected && !input_empty;

        v_flex()
            .w_full()
            .gap_3()
            .p_4()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(IconName::MessageSquare)
                            .with_size(px(16.0))
                            .text_color(muted),
                    )
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Chat")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Messages are kept in room memory and disappear when the room closes."),
            )
            .child(
                div()
                    .id("call-chat-messages")
                    .w_full()
                    .h(px(260.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.chat_scroll)
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().background)
                    .p_3()
                    .when(messages.is_empty(), |this| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(muted)
                                .child("No messages yet. Say hello."),
                        )
                    })
                    .when(!messages.is_empty(), |this| {
                        this.child(v_flex().w_full().gap_3().children(messages))
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(Input::new(&self.chat_input).flex_1().disabled(!connected))
                    .child(
                        Button::new("call-chat-send")
                            .primary()
                            .icon(IconName::Send)
                            .label("Send")
                            .disabled(!can_send)
                            .on_click(cx.listener(|view, _, window, cx| view.send_chat(window, cx))),
                    ),
            )
            .when_some(self.chat_error.clone(), |this, error| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(format!("Chat error: {error}")),
                )
            })
            .into_any_element()
    }
}

impl Render for CallView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(media) = self.media.clone() else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_6()
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child("Media service is unavailable."),
                )
                .into_any_element();
        };

        let blocked_call = self.call.as_ref().and_then(|call| {
            let service = call.read(cx);
            if !service.is_blocked_for(self.account_id()) {
                return None;
            }
            Some(service.active_account_email().map(str::to_string))
        });
        if let Some(active_email) = blocked_call {
            return self.render_blocked(active_email.as_deref(), cx);
        }

        let (
            devices,
            loading_devices,
            devices_error,
            selected,
            state,
            format,
            error,
            preview,
            stats,
        ) = {
            let service = media.read(cx);
            (
                service.devices().to_vec(),
                service.devices_loading(),
                service.devices_error().map(str::to_string),
                service.selected_device().map(str::to_string),
                service.state(),
                service.format(),
                service.error().map(|error| error.to_string()),
                service.preview(),
                service.stats(),
            )
        };

        let (
            mic_state,
            mic_muted,
            mic_volume,
            remote_volume,
            mic_error,
            playback_error,
        ) = match &self.audio {
            Some(audio) => {
                let service = audio.read(cx);
                (
                    service.state(),
                    service.is_muted(),
                    service.volume(),
                    service.remote_volume(),
                    service.error().map(|error| error.to_string()),
                    service.playback_error().map(str::to_string),
                )
            }
            None => (
                MicrophoneState::Idle,
                false,
                0.0,
                0.0,
                None,
                None,
            ),
        };

        let (
            call_active,
            relay_only,
            call_snapshot,
            call_error,
            remote_previews,
            rooms,
            rooms_loading,
            rooms_error,
            creating_room,
            create_room_error,
        ) = match &self.call {
            Some(call) => {
                let service = call.read(cx);
                (
                    service.is_active(),
                    service.relay_only(),
                    service.snapshot().clone(),
                    service.error().map(str::to_string),
                    service.remote_previews().clone(),
                    service.rooms().to_vec(),
                    service.rooms_loading(),
                    service.rooms_error().map(str::to_string),
                    service.creating_room(),
                    service.create_room_error().map(str::to_string),
                )
            }
            None => (
                false,
                false,
                CallSnapshot::default(),
                Some("Call service is unavailable.".to_string()),
                BTreeMap::new(),
                Vec::new(),
                false,
                None,
                false,
                None,
            ),
        };
        let is_admin = call_snapshot
            .room
            .self_participant
            .as_ref()
            .is_some_and(|participant| participant.role == RoomRole::Admin);

        let local_media = LocalMediaViewState {
            devices,
            selected,
            state,
            loading_devices,
            devices_error,
            capture_error: error,
            mic_state,
            mic_muted,
            mic_volume,
            remote_volume,
            mic_error,
            playback_error,
        };

        if let Some(CallTileId::Remote(user_id)) = &self.focused_tile {
            let self_id = call_snapshot
                .room
                .self_participant
                .as_ref()
                .map(|participant| participant.user_id.as_str());
            let present = call_snapshot
                .room
                .participants
                .iter()
                .any(|participant| participant.user_id == *user_id)
                || call_snapshot.peers.contains_key(user_id);
            if self_id == Some(user_id.as_str()) || !present {
                self.focused_tile = None;
            }
        }

        let chat_len = call_snapshot.room.chat.len();
        if chat_len != self.last_chat_len {
            self.last_chat_len = chat_len;
            if chat_len > 0 {
                self.chat_scroll.scroll_to_bottom();
            }
        }

        let header = v_flex()
            .w_full()
            .gap_1()
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Calls"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Local camera preview and CallRoom video calls."),
            );

        if !call_active {
            let closed_notice = call_snapshot.room.closed_reason.map(|reason| match reason {
                CloseReason::AdminClosed => "The room was closed by the admin.".to_string(),
                CloseReason::Empty => "The room was closed because everyone left.".to_string(),
                CloseReason::Expired => "The room has expired.".to_string(),
            });
            let lobby = self.render_lobby(
                &rooms,
                rooms_loading,
                rooms_error,
                self.open_lobby_form,
                relay_only,
                creating_room,
                create_room_error,
                self.join_error.clone(),
                call_error,
                closed_notice,
                cx,
            );
            return div()
                .id("calls-page")
                .size_full()
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .w_full()
                        .p_6()
                        .gap_4()
                        .child(header)
                        .child(lobby),
                )
                .into_any_element();
        }

        let capture_line = format.map(|format| {
            format!(
                "{}x{} · {} fps · {} frames · {} dropped",
                format.width,
                format.height,
                format.fps(),
                stats.frames_captured,
                stats.encoder_dropped_frames
            )
        });
        let room_info = self.render_room_info(
            &call_snapshot,
            is_admin,
            capture_line,
            self.action_error.clone(),
            call_error,
            cx,
        );
        let stage = self.render_stage(
            &call_snapshot,
            &remote_previews,
            preview,
            &local_media,
            cx,
        );
        let chat_panel = self.render_chat(
            &call_snapshot,
            matches!(call_snapshot.room.connection, ConnectionState::Connected),
            cx,
        );
        let chat_on_side = window.viewport_size().width >= px(SIDE_CHAT_MIN_WIDTH);
        let video_area: AnyElement = if chat_on_side {
            h_flex()
                .w_full()
                .items_start()
                .gap_4()
                .child(div().flex_1().min_w(px(0.0)).child(stage))
                .child(div().w(px(340.0)).flex_shrink_0().child(chat_panel))
                .into_any_element()
        } else {
            v_flex()
                .w_full()
                .gap_4()
                .child(stage)
                .child(chat_panel)
                .into_any_element()
        };

        div()
            .id("calls-page")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .p_6()
                    .gap_4()
                    .child(header)
                    .child(room_info)
                    .child(video_area),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_meter_reaches_full_scale_at_normal_speech_level() {
        assert_eq!(volume_meter_level(0.0), 0);
        assert_eq!(volume_meter_level(0.02), 1);
        assert_eq!(volume_meter_level(0.05), 3);
        assert_eq!(volume_meter_level(0.1), VOLUME_METER_BARS);
        assert_eq!(volume_meter_level(0.5), VOLUME_METER_BARS);
    }
}
