use std::path::PathBuf;

/// Electron `app.getPath("userData")`-style data directory, joined with `gollum`.
///
/// - macOS: `~/Library/Application Support/gollum`
/// - Windows: `%APPDATA%\gollum`
/// - Linux: `~/.config/gollum`
pub fn default_app_data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        dirs::data_dir().map(|dir| dir.join("gollum"))
    }
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        dirs::config_dir().map(|dir| dir.join("gollum"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        dirs::config_dir()
            .or_else(dirs::data_dir)
            .map(|dir| dir.join("gollum"))
    }
}
