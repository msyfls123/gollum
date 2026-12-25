use gpui::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement, Render, Styled,
    Subscription, Window, div, px,
};
use gpui_kit::component::{
    ActiveTheme, Disableable, WindowExt as _,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputContentType, InputEvent, InputState},
    spinner::Spinner,
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;

use crate::accounts::Account;
use crate::auth::{AuthError, AuthUser};
use crate::controller::{self, AppController};
use crate::elements::default_avatar;
use crate::views::app::show_main_view;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    Login,
    Register,
}

pub enum LoginViewEvent {
    Authenticated(AuthUser),
}

impl EventEmitter<LoginViewEvent> for LoginView {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoginTab {
    Accounts,
    SignIn,
}

impl LoginTab {
    const ALL: [Self; 2] = [Self::Accounts, Self::SignIn];

    fn index(self) -> usize {
        match self {
            Self::Accounts => 0,
            Self::SignIn => 1,
        }
    }

    fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }
}

enum FormStatus {
    Idle,
    Submitting,
    Error(String),
}

pub struct LoginView {
    email_input: Entity<InputState>,
    password_input: Entity<InputState>,
    mode: AuthMode,
    tab: LoginTab,
    status: FormStatus,
    opening_account: Option<String>,
    _subscriptions: Vec<Subscription>,
    _controller_subscription: Subscription,
}

impl LoginView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let email_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("you@example.com"));
        let password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("At least 8 characters")
                .masked(true)
        });

        let subscriptions = vec![
            cx.subscribe_in(
                &email_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) && this.tab == LoginTab::SignIn
                    {
                        this.submit(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &password_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) && this.tab == LoginTab::SignIn
                    {
                        this.submit(window, cx);
                    }
                },
            ),
        ];

        let controller_subscription = cx.observe_global::<AppController>(|this, cx| {
            if controller::accounts(cx).is_empty() && this.tab == LoginTab::Accounts {
                this.tab = LoginTab::SignIn;
            }
            cx.notify();
        });

        let tab = if controller::accounts(cx).is_empty() {
            LoginTab::SignIn
        } else {
            LoginTab::Accounts
        };
        if tab == LoginTab::SignIn {
            email_input.update(cx, |input, cx| input.focus(window, cx));
        }

        Self {
            email_input,
            password_input,
            mode: AuthMode::Login,
            tab,
            status: FormStatus::Idle,
            opening_account: None,
            _subscriptions: subscriptions,
            _controller_subscription: controller_subscription,
        }
    }

    pub fn set_error(&mut self, message: impl Into<String>) {
        self.status = FormStatus::Error(message.into());
    }

    fn busy(&self) -> bool {
        matches!(self.status, FormStatus::Submitting) || self.opening_account.is_some()
    }

    fn select_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let Some(tab) = LoginTab::from_index(index) else {
            return;
        };
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        if tab == LoginTab::SignIn {
            self.email_input.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    fn switch_mode(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        self.mode = match self.mode {
            AuthMode::Login => AuthMode::Register,
            AuthMode::Register => AuthMode::Login,
        };
        self.status = FormStatus::Idle;
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab != LoginTab::SignIn || self.busy() {
            return;
        }

        let email = self.email_input.read(cx).value().trim().to_string();
        let password = self.password_input.read(cx).value().to_string();
        if let Err(message) = validate_credentials(&email, &password) {
            self.status = FormStatus::Error(message.to_string());
            cx.notify();
            return;
        }

        if let Some(account) = controller::find_account_by_email(cx, &email) {
            self.status = FormStatus::Idle;
            cx.notify();
            self.show_duplicate_account_dialog(account, window, cx);
            return;
        }

        let Some(store) = controller::store(cx) else {
            self.status = FormStatus::Error("Unable to access application data.".to_string());
            cx.notify();
            return;
        };
        let base_url = match controller::default_base_url_for_startup() {
            Ok(url) => url,
            Err(error) => {
                self.status = FormStatus::Error(auth_error_message(&error));
                cx.notify();
                return;
            }
        };

        let mode = self.mode;
        self.status = FormStatus::Submitting;
        cx.notify();

        let task = cx.background_spawn(async move {
            match mode {
                AuthMode::Login => store.login(&base_url, &email, &password),
                AuthMode::Register => store.register(&base_url, &email, &password),
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, window, cx| match result {
                Ok(account) => {
                    view.status = FormStatus::Idle;
                    cx.emit(LoginViewEvent::Authenticated(account.user.clone()));
                    show_main_view(account, window, cx);
                }
                Err(error) => {
                    view.status = FormStatus::Error(auth_error_message(&error));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn show_duplicate_account_dialog(
        &mut self,
        account: Account,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let email = account.email().to_string();
        let account_for_dialog = account.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            let account = account_for_dialog.clone();
            alert
                .title("Account already signed in")
                .description(format!(
                    "{email} is already signed in. Open the existing account instead of signing in again."
                ))
                .ok_text("Open account")
                .cancel_text("Cancel")
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    if let Some(view) = view.upgrade() {
                        view.update(cx, |view, cx| {
                            view.open_account(account.clone(), window, cx);
                        });
                    }
                    true
                })
        });
    }

    fn open_account(&mut self, account: Account, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }

        if controller::account_window_handle(cx, account.id()).is_some() {
            controller::open_account_window(account.id(), cx);
            return;
        }

        let Some(store) = controller::store(cx) else {
            self.status = FormStatus::Error("Unable to access application data.".to_string());
            cx.notify();
            return;
        };

        self.opening_account = Some(account.id().to_string());
        self.status = FormStatus::Idle;
        cx.notify();

        let task = cx
            .background_spawn(async move { controller::validate_account(&store, &account) });

        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.opening_account = None;
                match result {
                    Ok(account) => {
                        if controller::account_window_handle(cx, account.id()).is_some() {
                            controller::open_account_window(account.id(), cx);
                            cx.notify();
                        } else {
                            show_main_view(account, window, cx);
                        }
                    }
                    Err(error) => {
                        controller::refresh_accounts(cx);
                        view.status = FormStatus::Error(auth_error_message(&error));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn render_error(&self, cx: &Context<Self>) -> Option<gpui_kit::AnyElement> {
        match &self.status {
            FormStatus::Error(message) => Some(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(message.clone())
                    .into_any_element(),
            ),
            _ => None,
        }
    }

    fn render_accounts_tab(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let accounts = controller::accounts(cx);
        if accounts.is_empty() {
            return v_flex()
                .w_full()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("No accounts are signed in on this device."),
                )
                .child(
                    Button::new("login-empty-sign-in")
                        .secondary()
                        .w_full()
                        .label("Sign in")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.select_tab(LoginTab::SignIn.index(), window, cx);
                        })),
                );
        }

        let busy = self.busy();
        let opening = self.opening_account.clone();
        let rows = accounts.into_iter().map(|account| {
            let is_opening = opening.as_deref() == Some(account.id());
            let is_active = controller::account_window_handle(cx, account.id()).is_some();
            let account_for_click = account.clone();
            let id = format!("login-account-{}", account.id());
            Button::new(id)
                .ghost()
                .w_full()
                .h(px(48.0))
                .p_2()
                .rounded_lg()
                .disabled(busy)
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.open_account(account_for_click.clone(), window, cx);
                }))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_3()
                        .child(default_avatar(account.email(), 32.0))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .items_start()
                                .child(div().text_sm().child(account.email().to_string())),
                        )
                        .when(is_active, |this| {
                            this.child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(cx.theme().accent)
                                    .text_color(cx.theme().accent_foreground)
                                    .text_xs()
                                    .child("Active"),
                            )
                        })
                        .when(is_opening, |this| this.child(Spinner::new())),
                )
                .into_any_element()
        });

        v_flex()
            .w_full()
            .gap_1()
            .children(rows)
            .when_some(self.render_error(cx), |this, error| this.child(error))
    }

    fn render_sign_in_tab(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let busy = self.busy();
        let submitting = matches!(self.status, FormStatus::Submitting);
        let (submit_label, password_type) = match self.mode {
            AuthMode::Login => ("Sign in", InputContentType::Password),
            AuthMode::Register => ("Create account", InputContentType::NewPassword),
        };
        let switch_label = match self.mode {
            AuthMode::Login => "Don't have an account? Register",
            AuthMode::Register => "Already have an account? Sign in",
        };

        v_flex()
            .w_full()
            .gap_4()
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_sm().child("Email"))
                    .child(
                        Input::new(&self.email_input)
                            .w_full()
                            .content_type(InputContentType::EmailAddress)
                            .disabled(busy),
                    ),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(div().text_sm().child("Password"))
                    .child(
                        Input::new(&self.password_input)
                            .w_full()
                            .content_type(password_type)
                            .disabled(busy),
                    ),
            )
            .when_some(self.render_error(cx), |this, error| this.child(error))
            .child(
                Button::new("login-submit")
                    .primary()
                    .w_full()
                    .label(submit_label)
                    .loading(submitting)
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.submit(window, cx);
                    })),
            )
            .child(
                Button::new("login-mode-switch")
                    .link()
                    .label(switch_label)
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, _window, cx| {
                        view.switch_mode(cx);
                    })),
            )
    }
}

impl Render for LoginView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, subtitle) = match self.tab {
            LoginTab::Accounts => (
                "Choose an account",
                "Continue with an account signed in on this device.",
            ),
            LoginTab::SignIn => match self.mode {
                AuthMode::Login => (
                    "Sign in to gollum",
                    "Use your ebichu account to continue.",
                ),
                AuthMode::Register => (
                    "Create your account",
                    "Register with your email address.",
                ),
            },
        };
        let busy = self.busy();

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                v_flex()
                    .w(px(420.0))
                    .gap_4()
                    .p_6()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().popover)
                    .child(
                        v_flex()
                            .gap_1()
                            .child(div().text_2xl().child(title))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        TabBar::new("login-tabs")
                            .underline()
                            .w_full()
                            .selected_index(self.tab.index())
                            .children(LoginTab::ALL.iter().map(|tab| {
                                let label = match tab {
                                    LoginTab::Accounts => "Accounts",
                                    LoginTab::SignIn => "Sign in",
                                };
                                Tab::new().label(label).disabled(busy)
                            }))
                            .on_click(cx.listener(|view, index, window, cx| {
                                view.select_tab(*index, window, cx);
                            })),
                    )
                    .child(match self.tab {
                        LoginTab::Accounts => self.render_accounts_tab(cx).into_any_element(),
                        LoginTab::SignIn => self.render_sign_in_tab(cx).into_any_element(),
                    }),
            )
    }
}


pub fn auth_error_message(error: &AuthError) -> String {
    match error {
        AuthError::InvalidEmail => "Please enter a valid email address.".to_string(),
        AuthError::WeakPassword => "Password must be at least 8 characters.".to_string(),
        AuthError::EmailTaken => {
            "This email is already registered. Try signing in instead.".to_string()
        }
        AuthError::InvalidCredentials => "Incorrect email or password.".to_string(),
        AuthError::InvalidSession => "Your session has expired. Please sign in again.".to_string(),
        AuthError::ForbiddenOrigin => "The login service rejected this app's origin.".to_string(),
        AuthError::Network(_) => {
            "Unable to reach login.ebichu.cc. Check your network connection.".to_string()
        }
        other => other.to_string(),
    }
}

fn validate_credentials(email: &str, password: &str) -> Result<(), &'static str> {
    if !is_valid_email(email.trim()) {
        return Err("Please enter a valid email address.");
    }
    if password.chars().count() < 8 {
        return Err("Password must be at least 8 characters.");
    }
    Ok(())
}

fn is_valid_email(email: &str) -> bool {
    if email.is_empty() || email.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_email_and_password() {
        assert!(validate_credentials("alice@example.com", "password123").is_ok());
        assert!(validate_credentials("alice@example", "password123").is_err());
        assert!(validate_credentials(" alice@example.com ", "password123").is_ok());
        assert!(validate_credentials("alice @example.com", "password123").is_err());
        assert!(validate_credentials("alice@example.com", "short").is_err());
        assert_eq!(
            validate_credentials("alice@example.com", "12345678"),
            Ok(())
        );
    }

    #[test]
    fn login_tab_indices_round_trip() {
        for (index, tab) in LoginTab::ALL.iter().copied().enumerate() {
            assert_eq!(tab.index(), index);
            assert_eq!(LoginTab::from_index(index), Some(tab));
        }
        assert_eq!(LoginTab::from_index(2), None);
    }
}
