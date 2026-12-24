use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use gpui::{App, Global, Window};
use gpui_kit::component::{Theme, ThemeMode};
use serde::{Deserialize, Serialize};

use crate::auth::default_app_data_dir;

const SETTINGS_FILE_NAME: &str = "settings.json";

/// The application-level theme preference. Unlike `ThemeMode`, this includes
/// following the operating system appearance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    Light,
    Dark,
    #[default]
    System,
}

impl ThemePreference {
    pub const ALL: [Self; 3] = [Self::Light, Self::Dark, Self::System];

    pub fn id(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::System => "System",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Light => 0,
            Self::Dark => 1,
            Self::System => 2,
        }
    }

    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }
}

/// Persisted application settings stored in
/// `<user data dir>/gollum/accounts/{id}/settings.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub theme: ThemePreference,
}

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

/// Path to `<user data dir>/gollum/settings.json` from the legacy
/// single-account layout. Migration moves it into the account directory.
pub fn legacy_settings_path() -> Option<PathBuf> {
    default_app_data_dir().map(|dir| legacy_settings_path_in(&dir))
}

/// Legacy settings path inside an explicit gollum data directory.
pub fn legacy_settings_path_in(data_dir: &Path) -> PathBuf {
    data_dir.join(SETTINGS_FILE_NAME)
}

/// Settings path for an account directory.
pub fn account_settings_path(account_dir: &Path) -> PathBuf {
    account_dir.join(SETTINGS_FILE_NAME)
}

/// Loads the theme preference from `path`, falling back to `System` when the
/// file is missing, corrupt, or contains an invalid value.
pub fn load_theme_preference_from(path: &Path) -> ThemePreference {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<AppSettings>(&bytes).ok())
        .map(|settings| settings.theme)
        .unwrap_or_default()
}


pub fn save_theme_preference_to(path: &Path, preference: ThemePreference) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "settings path has no parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;
    set_mode(parent, 0o700)?;

    let settings = AppSettings { theme: preference };
    let json = serde_json::to_vec_pretty(&settings)
        .map_err(|error| io::Error::new(io::ErrorKind::Other, error))?;
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, json)?;
    set_mode(&tmp_path, 0o600)?;

    if path.exists() {
        fs::remove_file(path)?;
    }
    fs::rename(&tmp_path, path)?;
    set_mode(path, 0o600)?;
    Ok(())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_preference_indices_round_trip() {
        for (index, preference) in ThemePreference::ALL.iter().copied().enumerate() {
            assert_eq!(preference.index(), index);
            assert_eq!(ThemePreference::from_index(index), Some(preference));
        }
        assert_eq!(ThemePreference::from_index(3), None);
    }

    #[test]
    fn loads_saved_theme_preference() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("gollum").join(SETTINGS_FILE_NAME);

        save_theme_preference_to(&path, ThemePreference::Dark).unwrap();
        assert_eq!(load_theme_preference_from(&path), ThemePreference::Dark);

        save_theme_preference_to(&path, ThemePreference::Light).unwrap();
        assert_eq!(load_theme_preference_from(&path), ThemePreference::Light);
    }

    #[test]
    fn falls_back_to_system_for_missing_corrupt_or_invalid_settings() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.json");

        assert_eq!(load_theme_preference_from(&path), ThemePreference::System);

        fs::write(&path, b"not json").unwrap();
        assert_eq!(load_theme_preference_from(&path), ThemePreference::System);

        fs::write(&path, br#"{"theme":"neon"}"#).unwrap();
        assert_eq!(load_theme_preference_from(&path), ThemePreference::System);

        fs::write(&path, br#"{"theme":"system"}"#).unwrap();
        assert_eq!(load_theme_preference_from(&path), ThemePreference::System);
    }

    #[test]
    fn default_legacy_settings_path_ends_with_gollum_settings_json() {
        let path = legacy_settings_path().expect("legacy settings path should resolve");
        assert!(path.ends_with(Path::new("gollum").join(SETTINGS_FILE_NAME)));
    }

    #[test]
    fn account_settings_path_lives_under_account_directory() {
        let account_dir = Path::new("/tmp/gollum/accounts/account-1");
        assert_eq!(
            account_settings_path(account_dir),
            account_dir.join(SETTINGS_FILE_NAME)
        );
    }

    #[cfg(unix)]
    #[test]
    fn restricts_settings_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("gollum");
        let path = data_dir.join(SETTINGS_FILE_NAME);
        save_theme_preference_to(&path, ThemePreference::Dark).unwrap();

        let dir_mode = fs::metadata(&data_dir).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }
}
