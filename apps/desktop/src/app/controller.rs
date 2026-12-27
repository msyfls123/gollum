use std::collections::{HashMap, HashSet};

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, BorrowAppContext as _, Entity, Global, TaskExt,
    Window, WindowBounds, WindowId, WindowOptions, px, size,
};

use crate::accounts::{
    Account, AccountStore, LegacyMigration, default_base_url, find_account,
    find_account_by_email as find_account_in_list, normalize_email, sort_accounts,
};
use crate::audio::AudioService;
use crate::auth::{AuthError, SessionCookie, SessionCookieStore, default_app_data_dir};
use crate::call::CallService;
use crate::location::{LocationService, location_cache_path};
use crate::media::MediaService;
use crate::menu::{self, MenuAction, MenuBarModel};
use crate::settings;
use crate::views::{AppView, auth_error_message};

const DEFAULT_WINDOW_WIDTH: f32 = 960.0;
const DEFAULT_WINDOW_HEIGHT: f32 = 640.0;

/// Application-wide state for multi-account sessions and managed windows.
pub struct AppController {
    store: Option<AccountStore>,
    fatal_error: Option<String>,
    accounts: Vec<Account>,
    login_window: Option<AnyWindowHandle>,
    account_windows: HashMap<String, AnyWindowHandle>,
    pending_login: bool,
    pending_accounts: HashSet<String>,
    location_service: Entity<LocationService>,
    media_service: Entity<MediaService>,
    audio_service: Entity<AudioService>,
    call_service: Entity<CallService>,
}

impl Global for AppController {}

impl AppController {
    fn store(&self) -> Result<&AccountStore, AuthError> {
        self.store.as_ref().ok_or_else(|| {
            AuthError::Protocol(
                self.fatal_error
                    .clone()
                    .unwrap_or_else(|| "application data directory is unavailable".into()),
            )
        })
    }

    pub fn menu_model(&self) -> MenuBarModel {
        let open_account_ids: HashSet<String> = self.account_windows.keys().cloned().collect();
        menu::build_menu_model(
            &self.accounts,
            self.login_window.is_some(),
            &open_account_ids,
        )
    }

    pub fn accounts(&self) -> &[Account] {
        &self.accounts
    }

    pub fn fatal_error(&self) -> Option<&str> {
        self.fatal_error.as_deref()
    }

    pub fn location_service(&self) -> Entity<LocationService> {
        self.location_service.clone()
    }

    pub fn media_service(&self) -> Entity<MediaService> {
        self.media_service.clone()
    }

    pub fn audio_service(&self) -> Entity<AudioService> {
        self.audio_service.clone()
    }

    pub fn call_service(&self) -> Entity<CallService> {
        self.call_service.clone()
    }
}

/// Initializes controller state, global menu actions, window tracking, and the
/// platform menu/tray. Call after `gpui_kit::init(cx)` and `settings::init(cx)`.
pub fn init(cx: &mut App) {
    let (store, location_cache, fatal_error) = match default_app_data_dir() {
        Some(data_dir) => (
            Some(AccountStore::new(data_dir.clone())),
            Some(location_cache_path(&data_dir)),
            None,
        ),
        None => (
            None,
            None,
            Some("Unable to resolve the application data directory.".to_string()),
        ),
    };
    let location_service = cx.new(|cx| LocationService::new(location_cache, cx));
    let media_service = cx.new(|_| MediaService::new());
    let audio_service = cx.new(|_| AudioService::new());
    let call_service = cx.new(|_| CallService::new());

    cx.set_global(AppController {
        store,
        fatal_error,
        accounts: Vec::new(),
        login_window: None,
        account_windows: HashMap::new(),
        pending_login: false,
        pending_accounts: HashSet::new(),
        location_service,
        media_service,
        audio_service,
        call_service,
    });

    menu::register_actions(cx);
    cx.on_window_closed(|cx, window_id| {
        handle_window_closed(cx, window_id);
    })
    .detach();

    #[cfg(target_os = "windows")]
    crate::tray::init(cx);

    sync_menus(cx);
}

pub fn fatal_error(cx: &App) -> Option<String> {
    cx.try_global::<AppController>()
        .and_then(|controller| controller.fatal_error.clone())
}

pub fn store(cx: &App) -> Option<AccountStore> {
    cx.try_global::<AppController>()
        .and_then(|controller| controller.store.clone())
}

pub fn accounts(cx: &App) -> Vec<Account> {
    cx.try_global::<AppController>()
        .map(|controller| controller.accounts.clone())
        .unwrap_or_default()
}

pub fn account(cx: &App, id: &str) -> Option<Account> {
    cx.try_global::<AppController>()
        .and_then(|controller| find_account(&controller.accounts, id).cloned())
}

pub fn find_account_by_email(cx: &App, email: &str) -> Option<Account> {
    cx.try_global::<AppController>()
        .and_then(|controller| {
            find_account_in_list(&controller.accounts, email).cloned()
        })
}

pub fn login_window_handle(cx: &App) -> Option<AnyWindowHandle> {
    cx.try_global::<AppController>()
        .and_then(|controller| controller.login_window)
}

pub fn account_window_handle(cx: &App, account_id: &str) -> Option<AnyWindowHandle> {
    cx.try_global::<AppController>()
        .and_then(|controller| controller.account_windows.get(account_id).copied())
}

/// Returns the application-wide shared `LocationService` entity.
pub fn location_service(cx: &App) -> Option<Entity<LocationService>> {
    cx.try_global::<AppController>()
        .map(AppController::location_service)
}

/// Returns the application-wide shared `MediaService` entity.
pub fn media_service(cx: &App) -> Option<Entity<MediaService>> {
    cx.try_global::<AppController>()
        .map(AppController::media_service)
}

/// Returns the application-wide shared `AudioService` entity.
pub fn audio_service(cx: &App) -> Option<Entity<AudioService>> {
    cx.try_global::<AppController>()
        .map(AppController::audio_service)
}

/// Returns the application-wide `CallService` entity.
pub fn call_service(cx: &App) -> Option<Entity<CallService>> {
    cx.try_global::<AppController>()
        .map(AppController::call_service)
}

/// Resolves the signed-in account that owns `window`, if it is an account
/// window.
pub fn account_for_window(cx: &App, window: &Window) -> Option<Account> {
    let handle = window.window_handle();
    let controller = cx.try_global::<AppController>()?;
    let account_id = controller
        .account_windows
        .iter()
        .find(|(_, candidate)| candidate.window_id() == handle.window_id())
        .map(|(id, _)| id.clone())?;
    find_account(&controller.accounts, &account_id).cloned()
}

/// Reads the session cookie for the account that owns `window`.
pub fn account_cookie_for_window(cx: &App, window: &Window) -> Option<SessionCookie> {
    let account = account_for_window(cx, window)?;
    let store = SessionCookieStore::new(account.dir).ok()?;
    store.cookie()
}

pub fn set_accounts(cx: &mut App, accounts: Vec<Account>) {
    if !cx.has_global::<AppController>() {
        return;
    }
    cx.update_global::<AppController, _>(|controller, _| {
        controller.accounts = accounts;
    });
    sync_menus(cx);
}

/// Re-reads active accounts from disk and refreshes menus.
pub fn refresh_accounts(cx: &mut App) {
    let accounts_result = match cx.try_global::<AppController>() {
        Some(controller) => match controller.store() {
            Ok(store) => store.list_active_accounts(),
            Err(error) => Err(error),
        },
        None => return,
    };

    if let Ok(accounts) = accounts_result {
        cx.update_global::<AppController, _>(|controller, _| {
            controller.accounts = accounts;
        });
    }
    sync_menus(cx);
}

/// Rebuilds the platform menu surfaces from the current controller snapshot.
pub fn sync_menus(cx: &mut App) {
    let Some(model) = cx
        .try_global::<AppController>()
        .map(AppController::menu_model)
    else {
        return;
    };

    #[cfg(target_os = "windows")]
    crate::tray::apply_menu(&model, cx);

    cx.set_menus(menu::to_gpui_menus(&model));
}

fn forget_window(window_id: WindowId, cx: &mut App) -> bool {
    if !cx.has_global::<AppController>() {
        return false;
    }

    cx.update_global::<AppController, _>(|controller, _| {
        let mut changed = false;
        if controller
            .login_window
            .is_some_and(|handle| handle.window_id() == window_id)
        {
            controller.login_window = None;
            changed = true;
        }

        let account_to_remove = controller
            .account_windows
            .iter()
            .find(|(_, handle)| handle.window_id() == window_id)
            .map(|(id, _)| id.clone());
        if let Some(id) = account_to_remove {
            controller.account_windows.remove(&id);
            controller.pending_accounts.remove(&id);
            changed = true;
        }
        changed
    })
}

fn handle_window_closed(cx: &mut App, window_id: WindowId) {
    if forget_window(window_id, cx) {
        sync_menus(cx);
    }
}

/// Closes `handle` after the current update completes. Closing from a menu or
/// action handler happens while the active window is already being updated;
/// deferring the removal avoids a re-entrant window update for that window.
fn request_close_window(handle: AnyWindowHandle, cx: &mut App) {
    let window_id = handle.window_id();
    cx.defer(move |cx| {
        if handle
            .update(cx, |_, window, _| window.remove_window())
            .is_err()
            && forget_window(window_id, cx)
        {
            sync_menus(cx);
        }
    });
}

/// Opens the initial application window. The root bootstrap view decides
/// whether to enter the single active account or show the login hub.
pub fn open_startup_window(cx: &mut App) {
    let bounds = Bounds::centered(
        None,
        size(px(DEFAULT_WINDOW_WIDTH), px(DEFAULT_WINDOW_HEIGHT)),
        cx,
    );
    gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        cx,
        |window, cx| {
            settings::install_system_appearance_sync(window);
            AppView::create(window, cx)
        },
    )
    .detach_and_log_err(cx);
    cx.activate(true);
}

/// Menu action: open the login window directly, regardless of how many
/// accounts are signed in on this device.
pub fn new_window(cx: &mut App) {
    open_login_window(cx);
}

/// Focuses the window at the 1-based index in the open window list used by the
/// Window menu (login window first, then open account windows).
pub fn focus_window_by_index(index: usize, cx: &mut App) {
    let Some(index) = index.checked_sub(1) else {
        return;
    };
    let Some(controller) = cx.try_global::<AppController>() else {
        return;
    };

    let mut handles = Vec::new();
    if let Some(handle) = controller.login_window {
        handles.push(handle);
    }
    for account in &controller.accounts {
        if let Some(handle) = controller.account_windows.get(account.id()) {
            handles.push(*handle);
        }
    }

    if let Some(handle) = handles.get(index).copied() {
        focus_window(handle, cx);
    }
}

/// Closes the currently focused window.
pub fn close_active_window(cx: &mut App) {
    let Some(handle) = cx.active_window() else {
        return;
    };
    request_close_window(handle, cx);
}

/// Toggles native fullscreen on the currently focused window.
pub fn toggle_active_window_fullscreen(cx: &mut App) {
    let Some(handle) = cx.active_window().or_else(|| cx.windows().into_iter().next()) else {
        return;
    };
    cx.defer(move |cx| {
        let _ = handle.update(cx, |_, window, _| window.toggle_fullscreen());
    });
}

pub fn open_login_window(cx: &mut App) {
    let existing = login_window_handle(cx);
    if let Some(handle) = existing {
        if focus_window(handle, cx) {
            return;
        }
        cx.update_global::<AppController, _>(|controller, _| {
            controller.login_window = None;
        });
    }

    if cx
        .try_global::<AppController>()
        .is_some_and(|controller| controller.pending_login)
    {
        return;
    }
    cx.update_global::<AppController, _>(|controller, _| {
        controller.pending_login = true;
    });

    let bounds = Bounds::centered(
        None,
        size(px(DEFAULT_WINDOW_WIDTH), px(DEFAULT_WINDOW_HEIGHT)),
        cx,
    );
    let task = gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        cx,
        |window, cx| {
            settings::install_system_appearance_sync(window);
            AppView::create_for_login(window, cx)
        },
    );

    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            if result.is_err() {
                cx.update_global::<AppController, _>(|controller, _| {
                    controller.pending_login = false;
                });
                sync_menus(cx);
            }
        });
    })
    .detach();
    cx.activate(true);
}

pub fn open_account_window(account_id: &str, cx: &mut App) {
    let Some(account) = account(cx, account_id) else {
        refresh_accounts(cx);
        let Some(account) = account(cx, account_id) else {
            return;
        };
        open_account_window_for(account, cx);
        return;
    };
    open_account_window_for(account, cx);
}

fn open_account_window_for(account: Account, cx: &mut App) {
    let existing = account_window_handle(cx, account.id());
    if let Some(handle) = existing {
        if focus_window(handle, cx) {
            return;
        }
        cx.update_global::<AppController, _>(|controller, _| {
            controller.account_windows.remove(account.id());
        });
    }

    if cx.try_global::<AppController>().is_some_and(|controller| {
        controller.pending_accounts.contains(account.id())
    }) {
        return;
    }

    let account_id = account.id().to_string();
    cx.update_global::<AppController, _>(|controller, _| {
        controller.pending_accounts.insert(account_id.clone());
    });

    let bounds = Bounds::centered(
        None,
        size(px(DEFAULT_WINDOW_WIDTH), px(DEFAULT_WINDOW_HEIGHT)),
        cx,
    );
    let account_for_window = account.clone();
    let task = gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        cx,
        move |window, cx| {
            settings::install_system_appearance_sync(window);
            AppView::create_for_account(account_for_window.clone(), window, cx)
        },
    );

    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            if result.is_err() {
                cx.update_global::<AppController, _>(|controller, _| {
                    controller.pending_accounts.remove(&account_id);
                });
                sync_menus(cx);
            }
        });
    })
    .detach();
    cx.activate(true);
}

pub fn close_login_window(cx: &mut App) {
    let Some(handle) = login_window_handle(cx) else {
        return;
    };
    request_close_window(handle, cx);
}

pub fn close_account_window(account_id: &str, cx: &mut App) {
    let Some(handle) = account_window_handle(cx, account_id) else {
        return;
    };
    request_close_window(handle, cx);
}

pub fn sign_out_account(account_id: &str, cx: &mut App) {
    let Some(account) = account(cx, account_id) else {
        return;
    };
    let Some(store) = store(cx) else {
        return;
    };
    let Ok(client) = store.default_client_for(&account) else {
        return;
    };
    let task = cx.background_spawn(async move {
        let _ = client.logout();
    });
    let account_id = account.id().to_string();
    cx.spawn(async move |cx| {
        let _ = task.await;
        cx.update(|cx| finish_sign_out(&account_id, cx));
    })
    .detach();
}

fn finish_sign_out(account_id: &str, cx: &mut App) {
    if let Some(store) = store(cx)
        && let Ok(accounts) = store.list_active_accounts()
    {
        cx.update_global::<AppController, _>(|controller, _| {
            controller.accounts = accounts;
        });
    }

    let closed_handle = cx.update_global::<AppController, _>(|controller, _| {
        controller.pending_accounts.remove(account_id);
        controller.account_windows.remove(account_id)
    });
    if let Some(handle) = closed_handle {
        request_close_window(handle, cx);
    }
    sync_menus(cx);
}

/// Registers `handle` as the login window. Returns false when another live
/// login window already exists (the existing window is focused instead).
pub fn claim_login_window(handle: AnyWindowHandle, cx: &mut App) -> bool {
    let existing = login_window_handle(cx);
    if let Some(existing) = existing
        && existing.window_id() != handle.window_id()
        && focus_window(existing, cx)
    {
        return false;
    }

    cx.update_global::<AppController, _>(|controller, _| {
        let previous_account = controller
            .account_windows
            .iter()
            .find(|(_, candidate)| candidate.window_id() == handle.window_id())
            .map(|(id, _)| id.clone());
        if let Some(id) = previous_account {
            controller.account_windows.remove(&id);
            controller.pending_accounts.remove(&id);
        }
        controller.login_window = Some(handle);
        controller.pending_login = false;
    });
    true
}

/// Registers `handle` as the account window for `account`. Returns false when
/// another live window already exists for the same account.
pub fn claim_account_window(account: &Account, handle: AnyWindowHandle, cx: &mut App) -> bool {
    let existing = account_window_handle(cx, account.id());
    if let Some(existing) = existing
        && existing.window_id() != handle.window_id()
        && focus_window(existing, cx)
    {
        return false;
    }

    cx.update_global::<AppController, _>(|controller, _| {
        if controller
            .login_window
            .is_some_and(|candidate| candidate.window_id() == handle.window_id())
        {
            controller.login_window = None;
        }

        let previous_account = controller
            .account_windows
            .iter()
            .find(|(id, candidate)| {
                candidate.window_id() == handle.window_id() && id.as_str() != account.id()
            })
            .map(|(id, _)| id.clone());
        if let Some(id) = previous_account {
            controller.account_windows.remove(&id);
            controller.pending_accounts.remove(&id);
        }

        controller
            .account_windows
            .insert(account.id().to_string(), handle);
        controller.pending_accounts.remove(account.id());

        if let Some(existing) = controller
            .accounts
            .iter_mut()
            .find(|candidate| candidate.id() == account.id())
        {
            *existing = account.clone();
        } else {
            controller.accounts.push(account.clone());
        }
        sort_accounts(&mut controller.accounts);
    });
    true
}

fn focus_window(handle: AnyWindowHandle, cx: &mut App) -> bool {
    if handle
        .update(cx, |_, window, _| window.activate_window())
        .is_ok()
    {
        cx.activate(true);
        true
    } else {
        false
    }
}

pub fn auth_error(error: &AuthError) -> String {
    auth_error_message(error)
}

/// Applies the startup window policy to a freshly computed account list.
pub fn migration_error_message(migration: &Result<LegacyMigration, AuthError>) -> Option<String> {
    match migration {
        Ok(LegacyMigration::InvalidSession) => {
            Some(auth_error_message(&AuthError::InvalidSession))
        }
        Ok(_) => None,
        Err(error) => Some(auth_error_message(error)),
    }
}

/// Helper used by the bootstrap view to validate an account and refresh its
/// metadata from `/api/me`.
pub fn validate_account(
    store: &AccountStore,
    account: &Account,
) -> Result<Account, AuthError> {
    let client = store.default_client_for(account)?;
    let me = client.me()?;
    Ok(store
        .update_account_user(me.user)
        .unwrap_or_else(|_| account.clone()))
}

pub fn default_base_url_for_startup() -> Result<reqwest::Url, AuthError> {
    default_base_url()
}

/// Normalizes a candidate e-mail for duplicate-login checks.
pub fn normalized_email(email: &str) -> String {
    normalize_email(email)
}

/// Re-exported so tray/menu code can dispatch a `MenuAction` without reaching
/// into private controller state.
pub fn dispatch_menu_action(action: MenuAction, cx: &mut App) {
    menu::dispatch_menu_action(action, cx)
}
