use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme, Disableable,
    button::{Button, ButtonVariants},
    input::{Input, InputContentType, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement, Render, Styled,
    Subscription, Window, div, px,
};

use crate::auth::{AuthClient, AuthError, AuthUser};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    Login,
    Register,
}

pub enum LoginViewEvent {
    Authenticated(AuthUser),
}

impl EventEmitter<LoginViewEvent> for LoginView {}

enum FormStatus {
    Idle,
    Submitting,
    Error(String),
}

pub struct LoginView {
    auth: Arc<AuthClient>,
    email_input: Entity<InputState>,
    password_input: Entity<InputState>,
    mode: AuthMode,
    status: FormStatus,
    _subscriptions: Vec<Subscription>,
}

impl LoginView {
    pub fn new(auth: Arc<AuthClient>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let email_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("you@example.com")
        });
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
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.submit(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &password_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.submit(window, cx);
                    }
                },
            ),
        ];

        email_input.update(cx, |input, cx| input.focus(window, cx));

        Self {
            auth,
            email_input,
            password_input,
            mode: AuthMode::Login,
            status: FormStatus::Idle,
            _subscriptions: subscriptions,
        }
    }

    pub fn set_error(&mut self, message: impl Into<String>) {
        self.status = FormStatus::Error(message.into());
    }

    fn switch_mode(&mut self, cx: &mut Context<Self>) {
        if matches!(self.status, FormStatus::Submitting) {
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
        if matches!(self.status, FormStatus::Submitting) {
            return;
        }

        let email = self.email_input.read(cx).value().trim().to_string();
        let password = self.password_input.read(cx).value().to_string();
        if let Err(message) = validate_credentials(&email, &password) {
            self.status = FormStatus::Error(message.to_string());
            cx.notify();
            return;
        }

        let auth = self.auth.clone();
        let mode = self.mode;
        self.status = FormStatus::Submitting;
        cx.notify();

        let task = cx.background_spawn(async move {
            match mode {
                AuthMode::Login => auth.login(&email, &password),
                AuthMode::Register => auth.register(&email, &password),
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, _window, cx| {
                match result {
                    Ok(user) => {
                        view.status = FormStatus::Idle;
                        cx.emit(LoginViewEvent::Authenticated(user));
                    }
                    Err(error) => {
                        view.status = FormStatus::Error(auth_error_message(&error));
                    }
                }
                cx.notify();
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
}

impl Render for LoginView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let submitting = matches!(self.status, FormStatus::Submitting);
        let (title, subtitle, submit_label, password_type) = match self.mode {
            AuthMode::Login => (
                "Sign in to gollum",
                "Use your ebichu account to continue.",
                "Sign in",
                InputContentType::Password,
            ),
            AuthMode::Register => (
                "Create your account",
                "Register with your email address.",
                "Create account",
                InputContentType::NewPassword,
            ),
        };
        let switch_label = match self.mode {
            AuthMode::Login => "Don't have an account? Register",
            AuthMode::Register => "Already have an account? Sign in",
        };

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                v_flex()
                    .w(px(360.0))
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
                        v_flex()
                            .gap_2()
                            .child(div().text_sm().child("Email"))
                            .child(
                                Input::new(&self.email_input)
                                    .w_full()
                                    .content_type(InputContentType::EmailAddress)
                                    .disabled(submitting),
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
                                    .disabled(submitting),
                            ),
                    )
                    .when_some(self.render_error(cx), |this, error| this.child(error))
                    .child(
                        Button::new("login-submit")
                            .primary()
                            .w_full()
                            .label(submit_label)
                            .loading(submitting)
                            .disabled(submitting)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.submit(window, cx);
                            })),
                    )
                    .child(
                        Button::new("login-mode-switch")
                            .link()
                            .label(switch_label)
                            .disabled(submitting)
                            .on_click(cx.listener(|view, _, _window, cx| {
                                view.switch_mode(cx);
                            })),
                    ),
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
}
