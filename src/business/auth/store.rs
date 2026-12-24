use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::auth::{AuthError, SessionCookie};

const COOKIE_FILE_NAME: &str = "cookies.json";

pub(crate) fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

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

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

pub struct SessionCookieStore {
    data_dir: PathBuf,
    cookie_path: PathBuf,
    cookie: RwLock<Option<SessionCookie>>,
}

impl SessionCookieStore {
    pub fn new(data_dir: PathBuf) -> Result<Self, AuthError> {
        fs::create_dir_all(&data_dir)?;
        set_mode(&data_dir, 0o700)?;
        let cookie_path = data_dir.join(COOKIE_FILE_NAME);
        let cookie = load_cookie(&cookie_path)?;
        Ok(Self {
            data_dir,
            cookie_path,
            cookie: RwLock::new(cookie),
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn cookie_path(&self) -> &Path {
        &self.cookie_path
    }

    /// Returns the current session cookie if it exists and has not expired.
    pub fn cookie(&self) -> Option<SessionCookie> {
        let now = now_unix_secs();
        let expired = {
            let guard = self.cookie.read().expect("cookie store lock poisoned");
            match guard.as_ref() {
                Some(cookie) if cookie.is_expired(now) => true,
                Some(cookie) => return Some(cookie.clone()),
                None => return None,
            }
        };

        if expired {
            let _ = self.clear();
        }
        None
    }

    pub fn set(&self, cookie: SessionCookie) -> Result<(), AuthError> {
        fs::create_dir_all(&self.data_dir)?;
        set_mode(&self.data_dir, 0o700)?;

        let json = serde_json::to_vec_pretty(&cookie)?;
        let tmp_path = self.cookie_path.with_extension("json.tmp");
        fs::write(&tmp_path, &json)?;
        set_mode(&tmp_path, 0o600)?;

        if self.cookie_path.exists() {
            fs::remove_file(&self.cookie_path)?;
        }
        fs::rename(&tmp_path, &self.cookie_path)?;
        set_mode(&self.cookie_path, 0o600)?;

        *self.cookie.write().expect("cookie store lock poisoned") = Some(cookie);
        Ok(())
    }

    pub fn clear(&self) -> Result<(), AuthError> {
        *self.cookie.write().expect("cookie store lock poisoned") = None;
        match fs::remove_file(&self.cookie_path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

fn load_cookie(path: &Path) -> Result<Option<SessionCookie>, AuthError> {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };

    match serde_json::from_str::<SessionCookie>(&contents) {
        Ok(cookie) if cookie.is_expired(now_unix_secs()) => {
            let _ = fs::remove_file(path);
            Ok(None)
        }
        Ok(cookie) => Ok(Some(cookie)),
        Err(_) => {
            let _ = fs::remove_file(path);
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::SESSION_COOKIE_NAME;

    fn sample_cookie(expires_at: i64) -> SessionCookie {
        SessionCookie {
            name: SESSION_COOKIE_NAME.to_string(),
            value: "token-abc".to_string(),
            domain: Some("ebichu.cc".to_string()),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            same_site: Some("Lax".to_string()),
            expires_at,
        }
    }

    #[test]
    fn persists_and_restores_cookie() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("gollum");
        let cookie = sample_cookie(now_unix_secs() + 3600);

        let store = SessionCookieStore::new(data_dir.clone()).unwrap();
        assert!(store.cookie().is_none());

        store.set(cookie.clone()).unwrap();
        assert!(store.cookie_path().exists());
        assert_eq!(store.cookie(), Some(cookie.clone()));

        let reloaded = SessionCookieStore::new(data_dir.clone()).unwrap();
        assert_eq!(reloaded.cookie(), Some(cookie));

        reloaded.clear().unwrap();
        assert!(!reloaded.cookie_path().exists());
        assert!(reloaded.cookie().is_none());
    }

    #[test]
    fn restores_expired_cookie_as_none_and_removes_file() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("gollum");
        let store = SessionCookieStore::new(data_dir.clone()).unwrap();
        store.set(sample_cookie(now_unix_secs() - 10)).unwrap();
        assert!(store.cookie().is_none());

        let reloaded = SessionCookieStore::new(data_dir).unwrap();
        assert!(reloaded.cookie().is_none());
        assert!(!reloaded.cookie_path().exists());
    }

    #[test]
    fn corrupted_cookie_file_is_ignored_and_removed() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("gollum");
        fs::create_dir_all(&data_dir).unwrap();
        let cookie_path = data_dir.join(COOKIE_FILE_NAME);
        fs::write(&cookie_path, "not json").unwrap();

        let store = SessionCookieStore::new(data_dir).unwrap();
        assert!(store.cookie().is_none());
        assert!(!cookie_path.exists());
    }

    #[test]
    fn default_data_dir_ends_with_gollum() {
        let dir = default_app_data_dir().expect("data dir should resolve");
        assert_eq!(dir.file_name().and_then(|name| name.to_str()), Some("gollum"));
    }

    #[cfg(unix)]
    #[test]
    fn restricts_cookie_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("gollum");
        let store = SessionCookieStore::new(data_dir.clone()).unwrap();
        store.set(sample_cookie(now_unix_secs() + 60)).unwrap();

        let dir_mode = fs::metadata(&data_dir).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(store.cookie_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }
}
