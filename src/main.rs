use std::sync::Arc;

use gpui::{
    Anchor, App, AppContext, Bounds, Context, Entity, FontWeight, IntoElement, ParentElement,
    QuitMode, Render, Styled, Subscription, TaskExt, Window, WindowBounds, WindowOptions, div, px,
    rgb, size,
};
use gpui_kit::application;
use gpui_kit::component::{
    ActiveTheme, button::{Button, ButtonVariants}, h_flex, input::{Input, InputState},
    menu::{DropdownMenu as _, PopupMenuItem}, spinner::Spinner, v_flex,
};
use gollum::auth::{AuthClient, AuthUser};
use gollum::avatar::avatar_for;
use gollum::login_view::{LoginView, LoginViewEvent, auth_error_message};

enum AppState {
    Restoring,
    LoggedOut,
    LoggedIn { user: AuthUser },
    Error(String),
}

struct AppView {
    auth: Option<Arc<AuthClient>>,
    state: AppState,
    login_view: Option<Entity<LoginView>>,
    _login_subscription: Option<Subscription>,
    name_input: Entity<InputState>,
    count: i32,
}

impl AppView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Enter your name...")
        });
        let (auth, state) = match AuthClient::new() {
            Ok(client) => {
                let auth = Arc::new(client);
                let state = if auth.is_authenticated() {
                    AppState::Restoring
                } else {
                    AppState::LoggedOut
                };
                (Some(auth), state)
            }
            Err(error) => (None, AppState::Error(auth_error_message(&error))),
        };

        Self {
            auth,
            state,
            login_view: None,
            _login_subscription: None,
            name_input,
            count: 0,
        }
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.state {
            AppState::Restoring => {
                if let Some(auth) = self.auth.clone() {
                    self.restore_session(auth, window, cx);
                }
            }
            AppState::LoggedOut => self.open_login_view(window, cx, None),
            _ => {}
        }
    }

    fn open_login_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        initial_error: Option<String>,
    ) {
        let Some(auth) = self.auth.clone() else {
            self.state = AppState::LoggedOut;
            return;
        };

        let login_view = cx.new(|cx| LoginView::new(auth, window, cx));
        if let Some(error) = initial_error {
            login_view.update(cx, |view, cx| {
                view.set_error(error);
                cx.notify();
            });
        }

        self._login_subscription = Some(cx.subscribe(
            &login_view,
            |this: &mut Self, _, event: &LoginViewEvent, cx| {
                let LoginViewEvent::Authenticated(user) = event;
                this.state = AppState::LoggedIn { user: user.clone() };
                this.login_view = None;
                this._login_subscription = None;
                cx.notify();
            },
        ));
        self.login_view = Some(login_view);
    }

    fn restore_session(&mut self, auth: Arc<AuthClient>, window: &Window, cx: &mut Context<Self>) {
        let task = cx.background_spawn(async move { auth.me() });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                match result {
                    Ok(me) => {
                        view.state = AppState::LoggedIn { user: me.user };
                        view.login_view = None;
                        view._login_subscription = None;
                    }
                    Err(error) => {
                        view.state = AppState::LoggedOut;
                        view.open_login_view(window, cx, Some(auth_error_message(&error)));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn logout(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(auth) = self.auth.clone() else {
            return;
        };

        self.state = AppState::Restoring;
        cx.notify();

        let task = cx.background_spawn(async move { auth.logout() });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.state = AppState::LoggedOut;
                let error = result.err().map(|error| auth_error_message(&error));
                view.open_login_view(window, cx, error);
                cx.notify();
            });
        })
        .detach();
    }

    fn render_app(&self, user: &AuthUser, cx: &mut Context<Self>) -> impl IntoElement {
        let background = cx.theme().background;
        let foreground = cx.theme().foreground;
        let border = cx.theme().border;
        let avatar = avatar_for(&user.email);
        let account_email = user.email.clone();
        let account_view = cx.entity().downgrade();

        v_flex()
            .size_full()
            .bg(background)
            .text_color(foreground)
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("gollum"),
                    )
                    .child(
                        Button::new("account-menu")
                            .ghost()
                            .rounded_full()
                            .p_0()
                            .w(px(36.0))
                            .h(px(36.0))
                            .child(
                                div()
                                    .w(px(32.0))
                                    .h(px(32.0))
                                    .rounded_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(rgb(avatar.bg_color))
                                    .text_color(rgb(0x000000))
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(avatar.initial),
                            )
                            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                                let email = account_email.clone();
                                let view = account_view.clone();
                                menu.accessibility_label("Account menu")
                                    .min_w(px(220.0))
                                    .item(PopupMenuItem::label(email))
                                    .separator()
                                    .item(PopupMenuItem::new("Log out").on_click(
                                        move |_, window, cx| {
                                            if let Some(view) = view.upgrade() {
                                                view.update(cx, |view, cx| {
                                                    view.logout(window, cx);
                                                });
                                            }
                                        },
                                    ))
                            }),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_4()
                    .child(div().text_3xl().child(self.count.to_string()))
                    .child(Input::new(&self.name_input))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("decrement")
                                    .secondary()
                                    .label("−")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.count -= 1;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("increment")
                                    .secondary()
                                    .label("+")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.count += 1;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }
}

impl Render for AppView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.state {
            AppState::Restoring => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .child(Spinner::new())
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("Restoring your session..."),
                )
                .into_any_element(),
            AppState::LoggedOut => {
                if let Some(login_view) = self.login_view.clone() {
                    div().size_full().child(login_view).into_any_element()
                } else {
                    error_view("Authentication is unavailable.", cx).into_any_element()
                }
            }
            AppState::Error(message) => error_view(message, cx).into_any_element(),
            AppState::LoggedIn { user } => self.render_app(user, cx).into_any_element(),
        }
    }
}

fn error_view(message: &str, cx: &mut Context<AppView>) -> impl IntoElement {
    let background = cx.theme().background;
    let foreground = cx.theme().foreground;
    let muted_foreground = cx.theme().muted_foreground;

    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .bg(background)
        .text_color(foreground)
        .child(div().text_lg().child("Unable to start gollum"))
        .child(
            div()
                .text_sm()
                .text_color(muted_foreground)
                .child(message.to_string()),
        )
}

fn main() {
    application()
        .with_assets(gpui_kit::assets::Assets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            gpui_kit::init(cx);

            let bounds = Bounds::centered(None, size(px(420.0), px(520.0)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let view = cx.new(|cx| AppView::new(window, cx));
                    view.update(cx, |view, cx| view.start(window, cx));
                    view
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
