use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement, Render, Styled, Window, div,
};
use gpui_kit::base::Root;
use gpui_kit::component::{ActiveTheme, spinner::Spinner, v_flex};

use crate::accounts::{Account, LegacyMigration};
use crate::controller;
use crate::settings;
use crate::views::login::{LoginView, auth_error_message};
use crate::views::main::MainView;

enum StartupMode {
    Auto,
    Login,
    Account(Account),
}

enum AppState {
    Restoring,
    Error(String),
}

enum AutoStartup {
    OpenAccount {
        accounts: Vec<Account>,
        account: Account,
    },
    ShowLogin {
        accounts: Vec<Account>,
        error: Option<String>,
    },
    Error(String),
}

/// Per-window bootstrap gate. It restores the session(s), decides whether the
/// window should show the login hub or an account's `MainView`, and replaces
/// the window root accordingly.
pub struct AppView {
    mode: StartupMode,
    state: AppState,
}

impl AppView {
    pub fn create(window: &mut Window, cx: &mut App) -> Entity<Self> {
        Self::create_with_mode(StartupMode::Auto, window, cx)
    }

    pub fn create_for_login(window: &mut Window, cx: &mut App) -> Entity<Self> {
        Self::create_with_mode(StartupMode::Login, window, cx)
    }

    pub fn create_for_account(account: Account, window: &mut Window, cx: &mut App) -> Entity<Self> {
        Self::create_with_mode(StartupMode::Account(account), window, cx)
    }

    fn create_with_mode(
        mode: StartupMode,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let view = cx.new(|cx| Self::new(mode, cx));
        view.update(cx, |view, cx| view.start(window, cx));
        view
    }

    fn new(mode: StartupMode, cx: &App) -> Self {
        let state = match controller::fatal_error(cx) {
            Some(message) => AppState::Error(message),
            None => AppState::Restoring,
        };
        Self { mode, state }
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.state, AppState::Error(_)) {
            return;
        }

        match &self.mode {
            StartupMode::Login => {
                window.defer(cx, move |window, cx| {
                    show_login_view(None, window, cx);
                });
            }
            StartupMode::Auto => self.start_auto(window, cx),
            StartupMode::Account(account) => {
                let account = account.clone();
                self.start_account(account, window, cx);
            }
        }
    }

    fn start_auto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = controller::store(cx) else {
            self.state = AppState::Error(
                controller::fatal_error(cx)
                    .unwrap_or_else(|| "Unable to access application data.".to_string()),
            );
            cx.notify();
            return;
        };
        let base_url = match controller::default_base_url_for_startup() {
            Ok(url) => url,
            Err(error) => {
                self.state = AppState::Error(auth_error_message(&error));
                cx.notify();
                return;
            }
        };

        let task = cx.background_spawn(async move {
            let migration = store.migrate_legacy(&base_url);
            let migration_error = controller::migration_error_message(&migration);
            let migrated_account = match &migration {
                Ok(LegacyMigration::Migrated(account)) => Some(account.clone()),
                _ => None,
            };

            let mut accounts = match store.list_active_accounts() {
                Ok(accounts) => accounts,
                Err(error) => return AutoStartup::Error(auth_error_message(&error)),
            };

            if accounts.len() == 1 {
                let account = accounts.remove(0);
                if let Some(migrated) = migrated_account
                    && migrated.id() == account.id()
                {
                    return AutoStartup::OpenAccount {
                        accounts: vec![migrated.clone()],
                        account: migrated,
                    };
                }

                return match controller::validate_account(&store, &account) {
                    Ok(account) => {
                        let accounts = store
                            .list_active_accounts()
                            .unwrap_or_else(|_| vec![account.clone()]);
                        AutoStartup::OpenAccount { accounts, account }
                    }
                    Err(error) => {
                        let accounts = store.list_active_accounts().unwrap_or_default();
                        AutoStartup::ShowLogin {
                            accounts,
                            error: Some(auth_error_message(&error)),
                        }
                    }
                };
            }

            AutoStartup::ShowLogin {
                accounts,
                error: migration_error,
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            let _ = this.update_in(cx, |view, window, cx| match outcome {
                AutoStartup::Error(message) => {
                    view.state = AppState::Error(message);
                    cx.notify();
                }
                AutoStartup::OpenAccount { accounts, account } => {
                    controller::set_accounts(cx, accounts);
                    show_main_view(account, window, cx);
                }
                AutoStartup::ShowLogin { accounts, error } => {
                    controller::set_accounts(cx, accounts);
                    show_login_view(error, window, cx);
                }
            });
        })
        .detach();
    }

    fn start_account(
        &mut self,
        account: Account,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = controller::store(cx) else {
            self.state = AppState::Error(
                controller::fatal_error(cx)
                    .unwrap_or_else(|| "Unable to access application data.".to_string()),
            );
            cx.notify();
            return;
        };

        let task = cx.background_spawn(async move { controller::validate_account(&store, &account) });

        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |_view, window, cx| {
                controller::refresh_accounts(cx);
                match result {
                    Ok(account) => show_main_view(account, window, cx),
                    Err(error) => {
                        show_login_view(Some(auth_error_message(&error)), window, cx);
                    }
                }
            });
        })
        .detach();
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
            AppState::Error(message) => error_view(message, cx).into_any_element(),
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

/// Replaces the window root with a freshly built [`LoginView`], preserving the
/// Base `Root` wrapper required by gpui-kit popups and window-level state.
pub(crate) fn show_login_view(
    initial_error: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    controller::refresh_accounts(cx);

    let handle = window.window_handle();
    if !controller::claim_login_window(handle, cx) {
        window.remove_window();
        return;
    }

    window.replace_root(cx, |window, cx| {
        let initial_error = initial_error.clone();
        let login = cx.new(|cx| {
            let mut view = LoginView::new(window, cx);
            if let Some(error) = initial_error {
                view.set_error(error);
            }
            view
        });
        Root::new(login, window, cx)
    });
    controller::sync_menus(cx);
}

/// Replaces the window root with a freshly built [`MainView`], preserving the
/// Base `Root` wrapper.
pub(crate) fn show_main_view(account: Account, window: &mut Window, cx: &mut App) {
    let handle = window.window_handle();
    if !controller::claim_account_window(&account, handle, cx) {
        window.remove_window();
        return;
    }

    settings::apply_account_theme(&account.dir, Some(window), cx);
    window.replace_root(cx, |window, cx| {
        let account = account.clone();
        let main = cx.new(|cx| MainView::new(account, window, cx));
        Root::new(main, window, cx)
    });
    controller::sync_menus(cx);
}
