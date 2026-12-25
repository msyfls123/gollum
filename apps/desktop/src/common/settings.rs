use std::path::Path;

use gpui::{App, Global, Window};
use gpui_kit::component::{Theme, ThemeMode};

pub use gollum_storage::{
    AppSettings, ThemePreference, account_settings_path, legacy_settings_path,
    legacy_settings_path_in, load_theme_preference_from, save_theme_preference_to,
};

/// Current theme preference shared through GPUI's global state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemePreferenceState(pub ThemePreference);

impl Global for ThemePreferenceState {}

pub fn current_theme_preference(cx: &App) -> ThemePreference {
    cx.try_global::<ThemePreferenceState>()
        .map(|state| state.0)
        .unwrap_or_default()
}

/// Initializes the default (System) theme preference. Call after
/// `gpui_kit::init(cx)` and before opening the first window. Account windows
/// apply their own persisted preference when they are shown.
pub fn init(cx: &mut App) {
    let preference = ThemePreference::System;
    cx.set_global(ThemePreferenceState(preference));
    apply_theme_preference(preference, None, cx);
}

/// Loads and applies the theme preference stored for an account directory.
pub fn apply_account_theme(
    account_dir: &Path,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    let preference = load_theme_preference_from(&account_settings_path(account_dir));
    cx.set_global(ThemePreferenceState(preference));
    apply_theme_preference(preference, window, cx);
}

/// Persists and immediately applies a new theme preference for an account.
pub fn set_account_theme_preference(
    account_dir: &Path,
    preference: ThemePreference,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    cx.set_global(ThemePreferenceState(preference));
    let _ = save_theme_preference_to(&account_settings_path(account_dir), preference);
    apply_theme_preference(preference, window, cx);
}

/// Applies a theme preference to the active gpui-kit theme.
pub fn apply_theme_preference(
    preference: ThemePreference,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    match preference {
        ThemePreference::Light => Theme::change(ThemeMode::Light, window, cx),
        ThemePreference::Dark => Theme::change(ThemeMode::Dark, window, cx),
        ThemePreference::System => Theme::sync_system_appearance(window, cx),
    }
}

/// Keeps the System preference in sync when the window's appearance changes.
pub fn install_system_appearance_sync(window: &mut Window) {
    window
        .observe_window_appearance(|window, cx| {
            if current_theme_preference(cx) == ThemePreference::System {
                apply_theme_preference(ThemePreference::System, Some(window), cx);
            }
        })
        .detach();
}
