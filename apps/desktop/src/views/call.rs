use gpui::{
    Anchor, App, Context, Entity, FontWeight, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement, Render, StatefulInteractiveElement as _, Styled, StyledImage as _, Subscription,
    Window, div, img, px, rgb,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;

use crate::controller;
use crate::media::{MediaService, MediaState};

/// Calls route: local camera preview, the first milestone of CallRoom media.
pub struct CallView {
    media: Option<Entity<MediaService>>,
    _service_subscription: Option<Subscription>,
    _release_subscription: Option<Subscription>,
}

impl CallView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let media = controller::media_service(cx);
        let service_subscription = media.as_ref().map(|media| {
            cx.observe(media, |_this: &mut Self, _media, cx| {
                cx.notify();
            })
        });
        let release_subscription = Some(cx.on_release(|view: &mut Self, cx: &mut App| {
            if let Some(media) = view.media.clone() {
                media.update(cx, |service, cx| service.release_preview(cx));
            }
        }));

        if let Some(media) = &media {
            media.update(cx, |service, cx| service.ensure_devices_loaded(cx));
        }

        Self {
            media,
            _service_subscription: service_subscription,
            _release_subscription: release_subscription,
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

        let error_message = error.or(devices_error);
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
                                    .child("Local camera preview for CallRoom video calls."),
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
