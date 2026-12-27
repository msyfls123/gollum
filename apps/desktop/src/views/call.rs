use std::collections::BTreeMap;
use std::sync::Arc;

use gpui::{
    Anchor, App, AppContext as _, AnyElement, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement,
    ObjectFit, ParentElement, Render, RenderImage, StatefulInteractiveElement as _, Styled,
    StyledImage as _, Subscription, Window, div, img, px, rgb,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    spinner::Spinner,
    switch::Switch,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;

use gollum_call::{CallSnapshot, ConnectionState, PeerCallSnapshot};

use crate::controller;
use crate::elements::default_avatar;
use crate::media::{MediaService, MediaState};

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

/// Calls route: local camera preview plus CallRoom room join and M2 status.
pub struct CallView {
    media: Option<Entity<MediaService>>,
    call: Option<Entity<crate::call::CallService>>,
    room_input: Entity<InputState>,
    password_input: Entity<InputState>,
    join_error: Option<String>,
    _service_subscription: Option<Subscription>,
    _call_subscription: Option<Subscription>,
    _release_subscription: Option<Subscription>,
    _input_subscriptions: Vec<Subscription>,
}

impl CallView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let media = controller::media_service(cx);
        let call = controller::call_service(cx);
        let room_input = cx.new(|cx| InputState::new(window, cx).placeholder("Room ID"));
        let password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Password (optional)")
                .masked(true)
        });

        let service_subscription = media.as_ref().map(|media| {
            cx.observe(media, |this: &mut Self, media, cx| {
                let active = media.read(cx).is_capture_active();
                if let Some(call) = this.call.clone() {
                    call.update(cx, |service, cx| service.set_local_video(active, cx));
                }
                cx.notify();
            })
        });
        let call_subscription = call.as_ref().map(|call| {
            cx.observe(call, |_this: &mut Self, _call, cx| {
                cx.notify();
            })
        });
        let input_subscriptions = vec![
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
        ];
        let release_subscription = Some(cx.on_release(|view: &mut Self, cx: &mut App| {
            if let Some(media) = view.media.clone() {
                media.update(cx, |service, cx| service.release_preview(cx));
            }
            if let Some(call) = view.call.clone() {
                call.update(cx, |service, cx| service.leave(cx));
            }
        }));

        if let Some(media) = &media {
            media.update(cx, |service, cx| service.ensure_devices_loaded(cx));
        }

        Self {
            media,
            call,
            room_input,
            password_input,
            join_error: None,
            _service_subscription: service_subscription,
            _call_subscription: call_subscription,
            _release_subscription: release_subscription,
            _input_subscriptions: input_subscriptions,
        }
    }

    fn start_camera(&mut self, cx: &mut Context<Self>) {
        if let Some(media) = &self.media {
            media.update(cx, |service, cx| service.start_camera(cx));
        }
    }

    fn stop_camera(&mut self, cx: &mut Context<Self>) {
        if let Some(media) = &self.media {
            media.update(cx, |service, cx| service.stop_camera(cx));
        }
    }

    fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        if let Some(media) = &self.media {
            media.update(cx, |service, cx| service.refresh_devices(cx));
        }
    }

    fn select_device(&mut self, device_id: String, cx: &mut Context<Self>) {
        if let Some(media) = &self.media {
            media.update(cx, |service, cx| service.select_device(device_id, cx));
        }
    }

    fn join_call(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(call) = self.call.clone() else {
            self.join_error = Some("Call service is unavailable.".to_string());
            cx.notify();
            return;
        };
        let room_id = self.room_input.read(cx).value().trim().to_string();
        let password = self.password_input.read(cx).value().to_string();
        let cookie = controller::account_cookie_for_window(cx, window);
        let result = call.update(cx, |service, cx| {
            service.join(room_id, Some(password), cookie, cx)
        });
        match result {
            Ok(()) => {
                self.join_error = None;
                self.password_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                cx.notify();
            }
            Err(message) => {
                self.join_error = Some(message);
                cx.notify();
            }
        }
    }

    fn leave_call(&mut self, cx: &mut Context<Self>) {
        if let Some(call) = self.call.clone() {
            call.update(cx, |service, cx| service.leave(cx));
        }
        self.join_error = None;
        cx.notify();
    }

    fn set_relay_only(&mut self, relay_only: bool, cx: &mut Context<Self>) {
        if let Some(call) = self.call.clone() {
            call.update(cx, |service, cx| service.set_relay_only(relay_only, cx));
        }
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
        devices: &[crate::media::CameraDeviceInfo],
        selected: Option<&str>,
        state: &MediaState,
        loading_devices: bool,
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

        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap_3()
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
            )
    }

    fn render_call_controls(
        &self,
        active: bool,
        relay_only: bool,
        connection: ConnectionState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let joining = matches!(connection, ConnectionState::Joining);

        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(
                Input::new(&self.room_input)
                    .w(px(220.0))
                    .disabled(active || joining),
            )
            .child(
                Input::new(&self.password_input)
                    .w(px(200.0))
                    .disabled(active || joining),
            )
            .child(
                Switch::new("call-relay-only")
                    .checked(relay_only)
                    .label("Relay only")
                    .disabled(active || joining)
                    .on_click(cx.listener(|view, checked: &bool, _, cx| {
                        view.set_relay_only(*checked, cx);
                    })),
            )
            .when(!active, |this| {
                this.child(
                    Button::new("call-join")
                        .primary()
                        .label(if joining { "Joining..." } else { "Join room" })
                        .loading(joining)
                        .disabled(joining)
                        .on_click(cx.listener(|view, _, window, cx| view.join_call(window, cx))),
                )
            })
            .when(active, |this| {
                this.child(
                    Button::new("call-leave")
                        .secondary()
                        .label("Leave call")
                        .on_click(cx.listener(|view, _, _, cx| view.leave_call(cx))),
                )
            })
    }

    fn render_call_status(
        &self,
        snapshot: &CallSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let self_id = snapshot
            .room
            .self_participant
            .as_ref()
            .map(|participant| participant.user_id.clone());
        let room_label = snapshot
            .room
            .room
            .as_ref()
            .map(|room| format!("Room: {} ({})", room.name, room.id));
        let participant_rows: Vec<AnyElement> = snapshot
            .room
            .participants
            .iter()
            .map(|participant| {
                let is_self = self_id.as_deref() == Some(participant.user_id.as_str());
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!(
                        "{}{} · {}{}",
                        participant.email,
                        if is_self { " (you)" } else { "" },
                        format!("{:?}", participant.role).to_lowercase(),
                        if participant.online {
                            ""
                        } else {
                            " · offline"
                        },
                    ))
                    .into_any_element()
            })
            .collect();
        let peer_rows: Vec<AnyElement> = snapshot
            .peers
            .iter()
            .map(|(user_id, peer)| render_peer_stats(user_id, peer))
            .collect();

        v_flex()
            .w_full()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!(
                                "Call status: {}",
                                connection_label(snapshot.room.connection)
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!(
                                "Relay: {}",
                                if snapshot.relay { "on" } else { "off" }
                            )),
                    ),
            )
            .when_some(room_label, |this, label| {
                this.child(div().text_sm().child(label))
            })
            .when(!participant_rows.is_empty(), |this| {
                this.child(
                    v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child("Participants"))
                        .children(participant_rows),
                )
            })
            .when(!peer_rows.is_empty(), |this| {
                this.child(
                    v_flex()
                        .gap_2()
                        .child(div().text_xs().text_color(muted).child("Peers"))
                        .children(peer_rows),
                )
            })
    }

    fn render_preview(
        &self,
        preview: Option<std::sync::Arc<gpui::RenderImage>>,
        state: &MediaState,
        devices_empty: bool,
        loading_devices: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let container = div()
            .w_full()
            .max_w(px(720.0))
            .aspect_ratio(4.0 / 3.0)
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .overflow_hidden()
            .bg(rgb(0x000000));

        if let Some(image) = preview {
            return container.child(
                img(image)
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            );
        }

        let content = if loading_devices {
            v_flex()
                .gap_2()
                .items_center()
                .child(Spinner::new())
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Loading cameras..."),
                )
                .into_any_element()
        } else if devices_empty {
            v_flex()
                .gap_2()
                .items_center()
                .child(
                    Icon::new(IconName::CameraOff)
                        .with_size(px(48.0))
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("No camera was found"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Connect a camera and click Refresh."),
                )
                .into_any_element()
        } else if matches!(state, MediaState::Starting) {
            v_flex()
                .gap_2()
                .items_center()
                .child(Spinner::new())
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Starting camera..."),
                )
                .into_any_element()
        } else if matches!(state, MediaState::Failed) {
            v_flex()
                .gap_2()
                .items_center()
                .child(
                    Icon::new(IconName::CameraOff)
                        .with_size(px(48.0))
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Preview unavailable"),
                )
                .into_any_element()
        } else {
            v_flex()
                .gap_2()
                .items_center()
                .child(
                    Icon::new(IconName::Camera)
                        .with_size(px(48.0))
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Camera preview is off"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Click \"Start camera\" to begin previewing."),
                )
                .into_any_element()
        };

        container.child(
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_6()
                .child(content),
        )
    }

    fn render_remote_videos(
        &self,
        snapshot: &CallSnapshot,
        remote_previews: &BTreeMap<String, Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let self_id = snapshot
            .room
            .self_participant
            .as_ref()
            .map(|participant| participant.user_id.clone());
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
        if participants.is_empty() {
            return div().into_any_element();
        }

        let muted = cx.theme().muted_foreground;
        let tiles: Vec<AnyElement> = participants
            .iter()
            .map(|(user_id, email)| {
                let camera_off = snapshot
                    .room
                    .remote_media
                    .get(user_id)
                    .is_some_and(|state| !state.camera);
                let preview = if camera_off {
                    None
                } else {
                    remote_previews.get(user_id).cloned()
                };
                let viewport = div()
                    .w_full()
                    .aspect_ratio(4.0 / 3.0)
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .overflow_hidden()
                    .bg(rgb(0x000000));
                let viewport = if let Some(image) = preview {
                    viewport
                        .child(img(image).size_full().object_fit(ObjectFit::Contain))
                        .into_any_element()
                } else {
                    let label = if camera_off {
                        "Camera off"
                    } else {
                        "Waiting for video..."
                    };
                    viewport
                        .child(
                            v_flex()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .gap_2()
                                .p_4()
                                .child(default_avatar(email, 64.0))
                                .child(div().text_xs().text_color(muted).child(label)),
                        )
                        .into_any_element()
                };
                v_flex()
                    .w(px(360.0))
                    .gap_2()
                    .child(viewport)
                    .child(div().text_xs().text_color(muted).child(email.clone()))
                    .into_any_element()
            })
            .collect();

        v_flex()
            .w_full()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Remote video"),
            )
            .child(h_flex().w_full().flex_wrap().gap_3().children(tiles))
            .into_any_element()
    }
}

impl Render for CallView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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

        let (call_active, relay_only, call_snapshot, call_error, remote_previews) = match &self.call
        {
            Some(call) => {
                let service = call.read(cx);
                (
                    service.is_active(),
                    service.relay_only(),
                    service.snapshot().clone(),
                    service.error().map(str::to_string),
                    service.remote_previews().clone(),
                )
            }
            None => (
                false,
                false,
                CallSnapshot::default(),
                Some("Call service is unavailable.".to_string()),
                BTreeMap::new(),
            ),
        };

        let show_call_status = call_active
            || call_snapshot.room.room.is_some()
            || !matches!(call_snapshot.room.connection, ConnectionState::Idle)
            || call_snapshot.room.closed_reason.is_some();

        let error_message = self
            .join_error
            .clone()
            .or(call_error)
            .or(error)
            .or(devices_error);
        let status_line = format.map(|format| {
            format!(
                "{}x{} · {} fps · {} frames",
                format.width,
                format.height,
                format.fps(),
                stats.frames_captured
            )
        });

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
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Local camera preview and CallRoom video calls."),
                            ),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .gap_3()
                            .p_4()
                            .rounded(cx.theme().radius_lg)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().muted)
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Join a CallRoom room"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Start the camera below before joining to send video. Joining without a camera negotiates receive-only video."),
                            )
                            .child(self.render_call_controls(
                                call_active,
                                relay_only,
                                call_snapshot.room.connection,
                                cx,
                            ))
                            .when_some(call_snapshot.notice.clone(), |this, notice| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(notice),
                                )
                            })
                            .when(show_call_status, |this| {
                                this.child(self.render_call_status(&call_snapshot, cx))
                            }),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .gap_3()
                            .p_4()
                            .rounded(cx.theme().radius_lg)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().muted)
                            .child(self.render_capture_controls(
                                &devices,
                                selected.as_deref(),
                                &state,
                                loading_devices,
                                cx,
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(
                                        "The preview stays on the latest frame, so a slow UI never accumulates old frames.",
                                    ),
                            ),
                    )
                    .child(self.render_preview(
                        preview,
                        &state,
                        devices.is_empty(),
                        loading_devices,
                        cx,
                    ))
                    .child(self.render_remote_videos(&call_snapshot, &remote_previews, cx))
                    .when_some(status_line, |this, line| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(line),
                        )
                    })
                    .when_some(error_message, |this, message| {
                        this.child(
                            div()
                                .w_full()
                                .p_3()
                                .rounded(cx.theme().radius_lg)
                                .border_1()
                                .border_color(cx.theme().danger)
                                .text_sm()
                                .text_color(cx.theme().danger)
                                .child(message),
                        )
                    }),
            )
            .into_any_element()
    }
}
