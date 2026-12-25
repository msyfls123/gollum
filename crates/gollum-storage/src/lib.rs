//! Local persistence, file layout, and serialization helpers.

pub mod fs;
pub mod paths;
pub mod settings;

pub use fs::{ensure_private_dir, write_private_file};
pub use paths::default_app_data_dir;
pub use settings::{
    AppSettings, ThemePreference, account_settings_path, legacy_settings_path,
    legacy_settings_path_in, load_theme_preference_from, save_theme_preference_to,
};
