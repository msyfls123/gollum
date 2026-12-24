use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{
    AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement, Render, StatefulInteractiveElement as _, Styled, Subscription, Window, div, px,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme, Disableable,
    accordion::Accordion,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_maps::basemaps::{self, Basemap, LoadedBasemap};
use gpui_maps::camera_control::CameraTarget;
use gpui_maps::map_view::{MapPointerEvent, MapView};

use crate::controller;
use crate::location::{
    Location, LocationError, LocationRequest, LocationService, LocationSnapshot, LocationSource,
    ManualLocationInput,
};

const GLOBE_DEFAULT_ZOOM: f64 = 2.0;
const GLOBE_DEFAULT_CENTER: (f64, f64) = (0.0, 20.0);
const GLOBE_VIEW_WIDTH_PX: f64 = 800.0;
const GLOBE_HEIGHT_PX: f64 = 500.0;
const MAP_HEIGHT_FRACTION: f32 = 0.65;
const MIN_MAP_HEIGHT_PX: f32 = 320.0;
const GLOBE_CORNER_RADIUS: f64 = 8.0;
const GLOBE_RECENTER_DURATION: Duration = Duration::from_millis(700);
const MAP_LOAD_DELAY: Duration = Duration::from_millis(32);
const DEFAULT_MAP_SPAN_METERS: f64 = 10_000.0;
const MAP_ZOOM_STEP: f64 = 1.0;
const MAP_MIN_ZOOM: f64 = 1.0;
const MAP_MAX_ZOOM: f64 = 18.0;
const MAP_ZOOM_DURATION: Duration = Duration::from_millis(200);
const EARTH_CIRCUMFERENCE_METERS: f64 = 40_075_016.686;
const MAP_TILE_SIZE_PX: f64 = 512.0;
const LOCATION_MARKER_SOURCE: &str = "current-location";
const PENDING_ANCHOR_SOURCE: &str = "pending-anchor";

type LocationKey = (f64, f64, i64);

/// Shared tokio runtime used by `gpui-maps` for tile fetches and bakes.
///
/// It lives for the whole process so a `MapView` is never left holding a
/// handle to a runtime that has been dropped with its window.
fn map_runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("gollum-maps")
            .build()
            .expect("failed to create the gpui-maps runtime")
    })
}

pub struct LocationView {
    service: Option<Entity<LocationService>>,
    map: Option<Entity<MapView>>,
    map_error: Option<String>,
    latitude_input: Entity<InputState>,
    longitude_input: Entity<InputState>,
    label_input: Entity<InputState>,
    manual_error: Option<String>,
    open_accordion: Option<usize>,
    pending_anchor: Option<(f64, f64)>,
    map_height: f32,
    last_location: Option<LocationKey>,
    _service_subscription: Option<Subscription>,
    _map_subscription: Option<Subscription>,
    _input_subscriptions: Vec<Subscription>,
}

impl LocationView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let latitude_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("37.7749"));
        let longitude_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("-122.4194"));
        let label_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Optional label"));

        let input_subscriptions = vec![
            cx.subscribe_in(
                &latitude_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.apply_manual_location(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &longitude_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.apply_manual_location(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &label_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.apply_manual_location(window, cx);
                    }
                },
            ),
        ];

        let service = controller::location_service(cx);
        let snapshot = service
            .as_ref()
            .map(|service| service.read(cx).snapshot())
            .unwrap_or_default();

        let service_subscription = service.as_ref().map(|service| {
            cx.observe(service, |this, service, cx| {
                let snapshot = service.read(cx).snapshot();
                this.sync_map_with_snapshot(&snapshot, cx);
                cx.notify();
            })
        });

        let view = Self {
            service,
            map: None,
            map_error: None,
            latitude_input,
            longitude_input,
            label_input,
            manual_error: None,
            open_accordion: None,
            pending_anchor: None,
            map_height: GLOBE_HEIGHT_PX as f32,
            last_location: None,
            _service_subscription: service_subscription,
            _map_subscription: None,
            _input_subscriptions: input_subscriptions,
        };

        // If no location has ever been cached, ask the IP provider once on
        // first entry. The shared service deduplicates concurrent requests.
        if let (Some(service), true) = (
            &view.service,
            snapshot.current.is_none() && !snapshot.pending,
        ) {
            service.update(cx, |service, cx| {
                service.request_location(LocationRequest::cached(), cx);
            });
        }

        // Defer the map until the view switch has been painted, and compile
        // the basemap style off the UI thread so entering Location stays smooth.
        let background = cx.background_executor().clone();
        let load_task = cx.background_spawn(async move {
            background.timer(MAP_LOAD_DELAY).await;
            basemaps::load(Basemap::Liberty).map_err(|error| error.to_string())
        });
        cx.spawn_in(window, async move |this, cx| {
            let loaded = load_task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.install_map(loaded, window, cx)
            });
        })
        .detach();

        view
    }

    fn install_map(
        &mut self,
        loaded: Result<LoadedBasemap, String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.map_height = map_height_for_window(window);
        let loaded = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                self.map_error = Some(format!("Unable to load the map style: {error}"));
                cx.notify();
                return;
            }
        };

        let snapshot = self
            .service
            .as_ref()
            .map(|service| service.read(cx).snapshot())
            .unwrap_or_default();
        let (longitude, latitude, zoom) = match &snapshot.current {
            Some(location) => (
                location.longitude,
                location.latitude,
                zoom_for_area(
                    location.latitude,
                    self.map_height as f64,
                    DEFAULT_MAP_SPAN_METERS,
                ),
            ),
            None => (
                GLOBE_DEFAULT_CENTER.0,
                GLOBE_DEFAULT_CENTER.1,
                GLOBE_DEFAULT_ZOOM,
            ),
        };

        let LoadedBasemap {
            style,
            source,
            sprite,
            ..
        } = loaded;
        let runtime = map_runtime().handle().clone();
        let map = cx.new(|_| {
            MapView::new(
                longitude,
                latitude,
                zoom,
                GLOBE_VIEW_WIDTH_PX,
                self.map_height as f64,
                style,
                source,
                runtime.clone(),
            )
        });

        let current_geojson = snapshot
            .current
            .as_ref()
            .map(location_marker_geojson);
        let pending_anchor = self.pending_anchor;
        let pending_geojson = pending_anchor.map(anchor_marker_geojson);
        map.update(cx, |map, cx| {
            // Draw the map inside gpui's own scene instead of a native
            // `CAMetalLayer` over the window, so GPUI clipping, z-order and
            // overlay controls work and a pushed page (Settings) covers it.
            map.set_present_in_scene(true);
            map.set_pointer_events(true);
            map.set_corner_radius(GLOBE_CORNER_RADIUS);
            if let Some(geojson) = &current_geojson {
                if let Err(error) = map.set_source(LOCATION_MARKER_SOURCE, geojson, cx) {
                    eprintln!("location marker initialization failed: {error}");
                }
            }
            if let Some(geojson) = &pending_geojson {
                if let Err(error) = map.set_source(PENDING_ANCHOR_SOURCE, geojson, cx) {
                    eprintln!("location anchor initialization failed: {error}");
                }
            }
        });

        let map_subscription = cx.subscribe(
            &map,
            |this: &mut Self, _map, event: &MapPointerEvent, cx| {
                if let MapPointerEvent::Click { lon_lat, .. } = event {
                    this.anchor_location(*lon_lat, cx);
                }
            },
        );

        if let Some(sprite) = sprite {
            basemaps::spawn_sprites(map.downgrade(), sprite, None, runtime, cx);
        }

        self._map_subscription = Some(map_subscription);
        self.map = Some(map);
        self.map_error = None;
        self.last_location = snapshot.current.as_ref().map(location_key);
        cx.notify();
    }

    fn sync_map_with_snapshot(&mut self, snapshot: &LocationSnapshot, cx: &mut Context<Self>) {
        let key = snapshot.current.as_ref().map(location_key);
        if key == self.last_location {
            return;
        }
        self.last_location = key;

        let Some(map) = self.map.clone() else {
            return;
        };
        let current = snapshot.current.clone();
        let geojson = current
            .as_ref()
            .map(location_marker_geojson)
            .unwrap_or_else(empty_geojson);
        let target = current.as_ref().map(|location| {
            (
                location.longitude,
                location.latitude,
                zoom_for_area(
                    location.latitude,
                    self.map_height as f64,
                    DEFAULT_MAP_SPAN_METERS,
                ),
            )
        });

        map.update(cx, |map, cx| {
            if let Err(error) = map.set_source(LOCATION_MARKER_SOURCE, &geojson, cx) {
                eprintln!("location marker update failed: {error}");
            }
            if let Some((longitude, latitude, zoom)) = target {
                map.ease_to(
                    CameraTarget {
                        center: Some((longitude, latitude)),
                        zoom: Some(zoom),
                        ..Default::default()
                    },
                    GLOBE_RECENTER_DURATION,
                );
                cx.notify();
            }
        });
    }

    fn zoom_map(&mut self, delta: f64, cx: &mut Context<Self>) {
        let Some(map) = self.map.clone() else {
            return;
        };
        map.update(cx, |map, cx| {
            let current = map.camera_destination().zoom;
            let target = (current + delta).clamp(MAP_MIN_ZOOM, MAP_MAX_ZOOM);
            if (target - current).abs() < f64::EPSILON {
                return;
            }
            map.ease_to(
                CameraTarget {
                    zoom: Some(target),
                    ..Default::default()
                },
                MAP_ZOOM_DURATION,
            );
            cx.notify();
        });
    }

    /// Returns the camera to the location currently stored in the shared
    /// service, ignoring any pending anchor placed on the map.
    fn recenter_to_current(&mut self, cx: &mut Context<Self>) {
        let Some(map) = self.map.clone() else {
            return;
        };
        let current = self
            .service
            .as_ref()
            .and_then(|service| service.read(cx).snapshot().current);
        let Some(location) = current else {
            return;
        };
        let zoom = zoom_for_area(
            location.latitude,
            self.map_height as f64,
            DEFAULT_MAP_SPAN_METERS,
        );
        map.update(cx, |map, cx| {
            map.ease_to(
                CameraTarget {
                    center: Some((location.longitude, location.latitude)),
                    zoom: Some(zoom),
                    ..Default::default()
                },
                GLOBE_RECENTER_DURATION,
            );
            cx.notify();
        });
    }

    fn anchor_location(&mut self, lon_lat: (f64, f64), cx: &mut Context<Self>) {
        if let Err(error) = manual_input_from_globe_point(lon_lat) {
            self.manual_error = Some(error.to_string());
            cx.notify();
            return;
        }
        self.pending_anchor = Some(lon_lat);
        self.manual_error = None;
        self.sync_anchor_marker(cx);
        cx.notify();
    }

    fn confirm_pending_anchor(&mut self, cx: &mut Context<Self>) {
        let Some(lon_lat) = self.pending_anchor else {
            return;
        };
        let input = match manual_input_from_globe_point(lon_lat) {
            Ok(input) => input,
            Err(error) => {
                self.manual_error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let Some(service) = self.service.clone() else {
            self.manual_error = Some("Location service is unavailable.".to_string());
            cx.notify();
            return;
        };

        let result = service.update(cx, |service, cx| service.set_manual_location(input, cx));
        match result {
            Ok(_) => {
                self.pending_anchor = None;
                self.manual_error = None;
                self.sync_anchor_marker(cx);
            }
            Err(error) => {
                self.manual_error = Some(error.to_string());
            }
        }
        cx.notify();
    }

    fn cancel_pending_anchor(&mut self, cx: &mut Context<Self>) {
        if self.pending_anchor.take().is_some() {
            self.manual_error = None;
            self.sync_anchor_marker(cx);
            cx.notify();
        }
    }

    fn sync_anchor_marker(&mut self, cx: &mut Context<Self>) {
        let Some(map) = self.map.clone() else {
            return;
        };
        let geojson = self
            .pending_anchor
            .map(anchor_marker_geojson)
            .unwrap_or_else(empty_geojson);
        map.update(cx, |map, cx| {
            if let Err(error) = map.set_source(PENDING_ANCHOR_SOURCE, &geojson, cx) {
                eprintln!("location anchor update failed: {error}");
            }
        });
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(service) = self.service.clone() else {
            self.manual_error = Some("Location service is unavailable.".to_string());
            cx.notify();
            return;
        };
        service.update(cx, |service, cx| {
            service.request_location(LocationRequest::force_refresh(), cx);
        });
        cx.notify();
    }

    fn apply_manual_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let latitude = self.latitude_input.read(cx).value().to_string();
        let longitude = self.longitude_input.read(cx).value().to_string();
        let label = self.label_input.read(cx).value().to_string();
        let input = match ManualLocationInput::parse(&latitude, &longitude, &label) {
            Ok(input) => input,
            Err(error) => {
                self.manual_error = Some(error.to_string());
                cx.notify();
                return;
            }
        };

        let Some(service) = self.service.clone() else {
            self.manual_error = Some("Location service is unavailable.".to_string());
            cx.notify();
            return;
        };
        let result = service.update(cx, |service, cx| service.set_manual_location(input, cx));
        match result {
            Ok(_) => {
                self.manual_error = None;
                if self.pending_anchor.take().is_some() {
                    self.sync_anchor_marker(cx);
                }
                self.latitude_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.longitude_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.label_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
            Err(error) => {
                self.manual_error = Some(error.to_string());
            }
        }
        cx.notify();
    }

    fn clear_manual_location(&mut self, cx: &mut Context<Self>) {
        let Some(service) = self.service.clone() else {
            self.manual_error = Some("Location service is unavailable.".to_string());
            cx.notify();
            return;
        };
        let result = service.update(cx, |service, cx| service.clear_manual_location(cx));
        self.manual_error = result.err().map(|error| error.to_string());
        cx.notify();
    }

    fn render_globe(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut container = div()
            .id("location-globe")
            .relative()
            .w_full()
            .h(px(self.map_height))
            .flex_shrink_0()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .overflow_hidden()
            .bg(cx.theme().muted);

        if let Some(map) = &self.map {
            let has_current_location = self
                .service
                .as_ref()
                .is_some_and(|service| service.read(cx).snapshot().current.is_some());
            container = container.child(map.clone()).child(
                v_flex()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(12.0))
                    .justify_center()
                    .gap_1()
                    .occlude()
                    .child(
                        Button::new("map-recenter")
                            .outline()
                            .icon(IconName::LocateFixed)
                            .tooltip("Go to current location")
                            .disabled(!has_current_location)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.recenter_to_current(cx);
                            })),
                    )
                    .child(
                        Button::new("map-zoom-in")
                            .outline()
                            .icon(IconName::ZoomIn)
                            .tooltip("Zoom in")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.zoom_map(MAP_ZOOM_STEP, cx);
                            })),
                    )
                    .child(
                        Button::new("map-zoom-out")
                            .outline()
                            .icon(IconName::ZoomOut)
                            .tooltip("Zoom out")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.zoom_map(-MAP_ZOOM_STEP, cx);
                            })),
                    ),
            );
        } else if let Some(error) = &self.map_error {
            container = container.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_4()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Map unavailable"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(error.clone()),
                    ),
            );
        } else {
            container = container.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(Spinner::new())
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Loading map..."),
                    ),
            );
        }

        container
    }

    fn render_pending_anchor(
        &self,
        lon_lat: (f64, f64),
        service_available: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (longitude, latitude) = lon_lat;
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_3()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Pending location"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "Latitude {latitude:.4}, Longitude {longitude:.4}"
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Confirm to save this location, or cancel to remove the anchor."),
                    )
                    .when_some(self.manual_error.clone(), |this, error| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().danger)
                                .child(error),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("location-anchor-cancel")
                            .secondary()
                            .label("Cancel")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.cancel_pending_anchor(cx)
                            })),
                    )
                    .child(
                        Button::new("location-anchor-confirm")
                            .primary()
                            .label("Confirm")
                            .disabled(!service_available)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.confirm_pending_anchor(cx)
                            })),
                    ),
            )
    }

    fn render_current(
        &self,
        snapshot: &LocationSnapshot,
        service_available: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut card = v_flex()
            .w_full()
            .gap_2()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted);

        if !service_available {
            card = card.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child("Location service is unavailable."),
            );
        } else if let Some(location) = &snapshot.current {
            let is_manual = snapshot.manual || location.source == LocationSource::Manual;
            card = card
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(location.display_name()),
                        )
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(cx.theme().accent)
                                .text_color(cx.theme().accent_foreground)
                                .text_xs()
                                .child(if is_manual {
                                    "Manual"
                                } else {
                                    location.source.label()
                                }),
                        ),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(location.coordinates_label()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "Source: {} · Updated {}",
                            if is_manual {
                                "Manual"
                            } else {
                                location.source.label()
                            },
                            format_age(location.updated_at)
                        )),
                );
        } else {
            card = card.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(if snapshot.pending {
                        "Requesting your location..."
                    } else {
                        "No location available yet. Open Automatic location below to request an IP location, or click the map to place a location anchor."
                    }),
            );
        }

        if let Some(error) = &snapshot.last_error {
            card = card.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        }

        card
    }

    fn render_ip_controls(
        &self,
        snapshot: &LocationSnapshot,
        service_available: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pending = snapshot.pending;

        v_flex()
            .w_full()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "Requests your public IP address from ipinfo.io to estimate your location.",
                    ),
            )
            .when(pending, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Requesting your location..."),
                )
            })
            .when(snapshot.manual, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("A manual location overrides the IP location until you clear it."),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("location-refresh")
                            .primary()
                            .label(if snapshot.auto.is_some() {
                                "Refresh"
                            } else {
                                "Get location"
                            })
                            .loading(pending)
                            .disabled(pending || !service_available)
                            .on_click(cx.listener(|view, _, _, cx| view.refresh(cx))),
                    ),
            )
    }

    fn render_manual_form(
        &self,
        snapshot: &LocationSnapshot,
        service_available: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Enter latitude and longitude to override automatic location."),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_1()
                            .child(div().text_xs().child("Latitude"))
                            .child(Input::new(&self.latitude_input).w_full()),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_1()
                            .child(div().text_xs().child("Longitude"))
                            .child(Input::new(&self.longitude_input).w_full()),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(div().text_xs().child("Label (optional)"))
                    .child(Input::new(&self.label_input).w_full()),
            )
            .when_some(self.manual_error.clone(), |this, error| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("location-set-manual")
                            .secondary()
                            .label("Set location")
                            .disabled(!service_available)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.apply_manual_location(window, cx);
                            })),
                    )
                    .when(snapshot.manual, |this| {
                        this.child(
                            Button::new("location-clear-manual")
                                .secondary()
                                .label("Clear manual location")
                                .disabled(!service_available)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.clear_manual_location(cx)
                                })),
                        )
                    }),
            )
    }

    fn render_controls(
        &self,
        snapshot: &LocationSnapshot,
        service_available: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let open_accordion = self.open_accordion;

        Accordion::new("location-controls")
            .multiple(false)
            .w_full()
            .h_auto()
            .flex_shrink_0()
            .item(|item| {
                item.title("Automatic location (IP)")
                    .open(open_accordion == Some(0))
                    .child(self.render_ip_controls(snapshot, service_available, cx))
            })
            .item(|item| {
                item.title("Manual location")
                    .open(open_accordion == Some(1))
                    .child(self.render_manual_form(snapshot, service_available, cx))
            })
            .on_toggle_click(move |indices, _window, cx| {
                let open_accordion = indices.first().copied();
                let _ = view.update(cx, |this, cx| {
                    this.open_accordion = open_accordion;
                    cx.notify();
                });
            })
    }
}

impl Render for LocationView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self
            .service
            .as_ref()
            .map(|service| service.read(cx).snapshot())
            .unwrap_or_default();
        let service_available = self.service.is_some();
        self.map_height = map_height_for_window(window);
        let pending_anchor = self
            .pending_anchor
            .map(|lon_lat| {
                self.render_pending_anchor(lon_lat, service_available, cx)
                    .into_any_element()
            });

        // The outer element is the fixed-height scroll viewport; the inner
        // column keeps its natural height so children are not flex-shrunk and
        // the expanded accordion can grow beyond the viewport and scroll.
        div()
            .id("location-page")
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
                                    .child("Location"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Click the map to place a location anchor, then confirm to save it."),
                            ),
                    )
                    .child(self.render_globe(cx))
                    .when_some(pending_anchor, |this, bar| this.child(bar))
                    .child(self.render_current(&snapshot, service_available, cx))
                    .child(self.render_controls(&snapshot, service_available, cx)),
            )
    }
}

fn map_height_for_window(window: &Window) -> f32 {
    (f32::from(window.viewport_size().height) * MAP_HEIGHT_FRACTION).max(MIN_MAP_HEIGHT_PX)
}

fn zoom_for_area(latitude: f64, viewport_px: f64, span_meters: f64) -> f64 {
    if !latitude.is_finite() || !span_meters.is_finite() || span_meters <= 0.0 || viewport_px <= 0.0 {
        return GLOBE_DEFAULT_ZOOM;
    }
    let latitude = latitude.clamp(-85.0, 85.0);
    let meters_per_pixel = span_meters / viewport_px;
    let equator_scale = EARTH_CIRCUMFERENCE_METERS * latitude.to_radians().cos();
    let zoom = (equator_scale / (MAP_TILE_SIZE_PX * meters_per_pixel)).log2();
    if zoom.is_finite() {
        zoom.clamp(1.0, 18.0)
    } else {
        GLOBE_DEFAULT_ZOOM
    }
}

fn manual_input_from_globe_point(
    lon_lat: (f64, f64),
) -> Result<ManualLocationInput, LocationError> {
    let (longitude, latitude) = lon_lat;
    ManualLocationInput::new(latitude, longitude, None)
}

fn location_key(location: &Location) -> LocationKey {
    (location.latitude, location.longitude, location.updated_at)
}

fn empty_geojson() -> String {
    r#"{"type":"FeatureCollection","features":[]}"#.to_string()
}

fn location_marker_geojson(location: &Location) -> String {
    serde_json::json!({
        "type": "FeatureCollection",
        "features": [
            {
                "type": "Feature",
                "geometry": {
                    "type": "Point",
                    "coordinates": [location.longitude, location.latitude]
                },
                "properties": {
                    "circle-radius": 10,
                    "circle-color": "#ffffff"
                }
            },
            {
                "type": "Feature",
                "geometry": {
                    "type": "Point",
                    "coordinates": [location.longitude, location.latitude]
                },
                "properties": {
                    "circle-radius": 6,
                    "circle-color": "#2563eb"
                }
            }
        ]
    })
    .to_string()
}

fn anchor_marker_geojson(lon_lat: (f64, f64)) -> String {
    let (longitude, latitude) = lon_lat;
    serde_json::json!({
        "type": "FeatureCollection",
        "features": [
            {
                "type": "Feature",
                "geometry": {
                    "type": "Point",
                    "coordinates": [longitude, latitude]
                },
                "properties": {
                    "circle-radius": 13,
                    "circle-color": "#ffffff"
                }
            },
            {
                "type": "Feature",
                "geometry": {
                    "type": "Point",
                    "coordinates": [longitude, latitude]
                },
                "properties": {
                    "circle-radius": 9,
                    "circle-color": "#f97316"
                }
            },
            {
                "type": "Feature",
                "geometry": {
                    "type": "Point",
                    "coordinates": [longitude, latitude]
                },
                "properties": {
                    "circle-radius": 3,
                    "circle-color": "#ffffff"
                }
            }
        ]
    })
    .to_string()
}

fn format_age(updated_at: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let age = now.saturating_sub(updated_at).max(0);
    if age < 60 {
        "just now".to_string()
    } else if age < 3_600 {
        format!("{}m ago", age / 60)
    } else if age < 86_400 {
        format!("{}h ago", age / 3_600)
    } else {
        format!("{}d ago", age / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_location(latitude: f64, longitude: f64) -> Location {
        Location {
            latitude,
            longitude,
            label: None,
            city: None,
            region: None,
            country: None,
            postal_code: None,
            timezone: None,
            org: None,
            ip: None,
            accuracy_m: None,
            source: LocationSource::IpInfo,
            updated_at: 1_700_000_000,
        }
    }

    #[test]
    fn globe_click_uses_lon_lat_order() {
        let input = manual_input_from_globe_point((121.4737, 31.2304)).unwrap();
        assert_eq!(input.latitude, 31.2304);
        assert_eq!(input.longitude, 121.4737);
        assert_eq!(input.label, None);

        assert_eq!(
            manual_input_from_globe_point((181.0, 31.2304)).unwrap_err(),
            LocationError::InvalidLongitude
        );
        assert_eq!(
            manual_input_from_globe_point((121.4737, 91.0)).unwrap_err(),
            LocationError::InvalidLatitude
        );
    }

    #[test]
    fn location_marker_uses_geojson_lon_lat_order() {
        let geojson = location_marker_geojson(&sample_location(31.2304, 121.4737));
        let parsed: serde_json::Value = serde_json::from_str(&geojson).unwrap();
        let features = parsed["features"].as_array().unwrap();
        assert_eq!(features.len(), 2);
        assert_eq!(
            features[0]["geometry"]["coordinates"],
            serde_json::json!([121.4737, 31.2304])
        );
        assert_eq!(features[0]["properties"]["circle-radius"], 10);
        assert_eq!(features[1]["properties"]["circle-radius"], 6);
    }

    #[test]
    fn anchor_marker_uses_geojson_lon_lat_order() {
        let geojson = anchor_marker_geojson((121.4737, 31.2304));
        let parsed: serde_json::Value = serde_json::from_str(&geojson).unwrap();
        let features = parsed["features"].as_array().unwrap();
        assert_eq!(features.len(), 3);
        assert_eq!(
            features[0]["geometry"]["coordinates"],
            serde_json::json!([121.4737, 31.2304])
        );
        assert_eq!(features[1]["properties"]["circle-color"], "#f97316");
    }

    #[test]
    fn zoom_for_10km_uses_latitude_scaled_scale() {
        let shanghai = zoom_for_area(31.2304, GLOBE_HEIGHT_PX, DEFAULT_MAP_SPAN_METERS);
        let equator = zoom_for_area(0.0, GLOBE_HEIGHT_PX, DEFAULT_MAP_SPAN_METERS);
        assert!((shanghai - 11.71).abs() < 0.05, "unexpected zoom: {shanghai}");
        assert!((equator - 11.93).abs() < 0.05, "unexpected zoom: {equator}");
        assert!(zoom_for_area(31.2304, GLOBE_HEIGHT_PX, 5_000.0) > shanghai);
        assert_eq!(
            zoom_for_area(f64::NAN, GLOBE_HEIGHT_PX, DEFAULT_MAP_SPAN_METERS),
            GLOBE_DEFAULT_ZOOM
        );
    }
}
