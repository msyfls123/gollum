use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::Url;

use crate::auth::{
    AuthClient, AuthError, AuthUser, DEFAULT_BASE_URL, SessionCookie, SessionCookieStore,
};
use crate::settings;

const ACCOUNTS_DIR_NAME: &str = "accounts";
const ACCOUNT_FILE_NAME: &str = "account.json";

/// A signed-in account persisted under `<gollum data dir>/accounts/{id}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub user: AuthUser,
    pub dir: PathBuf,
}

impl Account {
    pub fn id(&self) -> &str {
        &self.user.id
    }

    pub fn email(&self) -> &str {
        &self.user.email
    }

    pub fn settings_path(&self) -> PathBuf {
        settings::account_settings_path(&self.dir)
    }
}

/// Outcome of migrating the legacy single-account files at the gollum data
/// directory root into `accounts/{id}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyMigration {
    /// No legacy session cookie was present.
    None,
    /// The legacy session was migrated into an account directory.
    Migrated(Account),
    /// The legacy session cookie was rejected by the server and cleared.
    InvalidSession,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountAuthOperation {
    Login,
    Register,
}

/// Multi-account persistence rooted at the gollum data directory.
///
/// Layout:
/// `<gollum data dir>/accounts/{id}/account.json`
/// `<gollum data dir>/accounts/{id}/cookies.json`
/// `<gollum data dir>/accounts/{id}/settings.json`
#[derive(Clone, Debug)]
pub struct AccountStore {
    data_dir: PathBuf,
}

impl AccountStore {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn accounts_dir(&self) -> PathBuf {
        self.data_dir.join(ACCOUNTS_DIR_NAME)
    }

    pub fn account_dir(&self, id: &str) -> Option<PathBuf> {
        is_valid_account_id(id).then(|| self.accounts_dir().join(id))
    }

    fn ensure_account_dir(&self, id: &str) -> Result<PathBuf, AuthError> {
        let dir = self
            .account_dir(id)
            .ok_or_else(|| AuthError::Protocol("invalid account id".into()))?;
        let accounts_dir = self.accounts_dir();
        fs::create_dir_all(&accounts_dir)?;
        set_mode(&accounts_dir, 0o700)?;
        fs::create_dir_all(&dir)?;
        set_mode(&dir, 0o700)?;
        Ok(dir)
    }

    /// Loads a single account when its directory, metadata, and session cookie
    /// are present and valid.
    pub fn load_account(&self, id: &str) -> Result<Option<Account>, AuthError> {
        let Some(dir) = self.account_dir(id) else {
            return Ok(None);
        };
        if !dir.is_dir() {
            return Ok(None);
        }
        self.load_account_from_dir(id, &dir)
    }

    fn load_account_from_dir(
        &self,
        id: &str,
        dir: &Path,
    ) -> Result<Option<Account>, AuthError> {
        let user = match read_account_metadata(dir)? {
            Some(user) if user.id == id => user,
            _ => return Ok(None),
        };

        // `SessionCookieStore` drops expired or corrupt cookies while loading.
        let cookies = SessionCookieStore::new(dir.to_path_buf())?;
        if cookies.cookie().is_none() {
            return Ok(None);
        }

        Ok(Some(Account {
            user,
            dir: dir.to_path_buf(),
        }))
    }

    /// Lists accounts that currently have a valid local session cookie, sorted
    /// by e-mail address for stable menus.
    pub fn list_active_accounts(&self) -> Result<Vec<Account>, AuthError> {
        let accounts_dir = self.accounts_dir();
        let entries = match fs::read_dir(&accounts_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };

        let mut accounts = Vec::new();
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !is_valid_account_id(&name) {
                continue;
            }
            if let Some(account) = self.load_account_from_dir(&name, &entry.path())? {
                accounts.push(account);
            }
        }

        sort_accounts(&mut accounts);
        Ok(accounts)
    }

    pub fn find_by_email(&self, email: &str) -> Result<Option<Account>, AuthError> {
        let accounts = self.list_active_accounts()?;
        Ok(find_account_by_email(&accounts, email).cloned())
    }

    pub fn client_for(&self, account: &Account, base_url: Url) -> Result<AuthClient, AuthError> {
        AuthClient::with_config(base_url, account.dir.clone())
    }

    pub fn default_client_for(&self, account: &Account) -> Result<AuthClient, AuthError> {
        self.client_for(account, default_base_url()?)
    }

    /// Persists the account metadata and session cookie under
    /// `accounts/{user.id}`. Existing settings are preserved.
    pub fn save_account_session(
        &self,
        user: AuthUser,
        cookie: SessionCookie,
    ) -> Result<Account, AuthError> {
        let dir = self.ensure_account_dir(&user.id)?;
        write_account_metadata(&dir, &user)?;

        let store = SessionCookieStore::new(dir.clone())?;
        store.set(cookie)?;

        Ok(Account { user, dir })
    }

    /// Updates `account.json` for an existing account without touching its
    /// session cookie.
    pub fn update_account_user(&self, user: AuthUser) -> Result<Account, AuthError> {
        let dir = self.ensure_account_dir(&user.id)?;
        write_account_metadata(&dir, &user)?;
        Ok(Account { user, dir })
    }

    /// Logs in or registers against the login service, then binds the
    /// resulting session to the account id returned by `/api/me`.
    pub fn authenticate(
        &self,
        base_url: &Url,
        email: &str,
        password: &str,
        operation: AccountAuthOperation,
    ) -> Result<Account, AuthError> {
        let temp_dir = self.data_dir.join(format!(
            ".pending-login-{}-{}",
            std::process::id(),
            now_nanos()
        ));

        let result = (|| -> Result<Account, AuthError> {
            let auth = AuthClient::with_config(base_url.clone(), temp_dir.clone())?;
            match operation {
                AccountAuthOperation::Login => {
                    auth.login(email, password)?;
                }
                AccountAuthOperation::Register => {
                    auth.register(email, password)?;
                }
            }

            // The canonical account id comes from `/api/me`.
            let me = auth.me()?;
            let cookie = auth.session_cookie().ok_or_else(|| {
                AuthError::Protocol("authentication did not produce a session cookie".into())
            })?;
            self.save_account_session(me.user, cookie)
        })();

        let _ = fs::remove_dir_all(&temp_dir);
        result
    }

    pub fn login(
        &self,
        base_url: &Url,
        email: &str,
        password: &str,
    ) -> Result<Account, AuthError> {
        self.authenticate(base_url, email, password, AccountAuthOperation::Login)
    }

    pub fn register(
        &self,
        base_url: &Url,
        email: &str,
        password: &str,
    ) -> Result<Account, AuthError> {
        self.authenticate(base_url, email, password, AccountAuthOperation::Register)
    }

    /// Migrates legacy root-level `cookies.json` and `settings.json` into
    /// `accounts/{id}`. Requires a successful `/api/me` call for the email and
    /// account id. Legacy files are only removed after the migration succeeds.
    pub fn migrate_legacy(&self, base_url: &Url) -> Result<LegacyMigration, AuthError> {
        let legacy_auth = AuthClient::with_config(base_url.clone(), self.data_dir.clone())?;
        if !legacy_auth.is_authenticated() {
            return Ok(LegacyMigration::None);
        }

        match legacy_auth.me() {
            Ok(me) => {
                let cookie = legacy_auth.session_cookie().ok_or_else(|| {
                    AuthError::Protocol("legacy session cookie disappeared during migration".into())
                })?;
                let account = self.migrate_legacy_session(me.user, cookie)?;
                Ok(LegacyMigration::Migrated(account))
            }
            Err(AuthError::InvalidSession) => Ok(LegacyMigration::InvalidSession),
            Err(error) => Err(error),
        }
    }

    /// File-level half of legacy migration, split out so it can be tested
    /// without contacting the login service.
    pub fn migrate_legacy_session(
        &self,
        user: AuthUser,
        cookie: SessionCookie,
    ) -> Result<Account, AuthError> {
        let account = self.save_account_session(user, cookie)?;

        let account_settings = settings::account_settings_path(&account.dir);
        let legacy_settings = settings::legacy_settings_path_in(&self.data_dir);
        if !account_settings.exists() && legacy_settings.exists() {
            let bytes = fs::read(&legacy_settings)?;
            let parent = account_settings.parent().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "account settings has no parent")
            })?;
            fs::create_dir_all(parent)?;
            set_mode(parent, 0o700)?;
            fs::write(&account_settings, bytes)?;
            set_mode(&account_settings, 0o600)?;
        }

        // Only remove legacy state after the account directory is complete.
        let legacy_cookies = SessionCookieStore::new(self.data_dir.clone())?;
        legacy_cookies.clear()?;
        if legacy_settings.exists() {
            fs::remove_file(legacy_settings)?;
        }

        Ok(account)
    }
}

pub fn default_base_url() -> Result<Url, AuthError> {
    Url::parse(DEFAULT_BASE_URL).map_err(|error| AuthError::InvalidUrl(error.to_string()))
}

pub fn is_valid_account_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-' || character == '_')
}

pub fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}

pub fn find_account_by_email<'a>(accounts: &'a [Account], email: &str) -> Option<&'a Account> {
    let email = normalize_email(email);
    accounts
        .iter()
        .find(|account| normalize_email(account.email()) == email)
}

pub fn find_account<'a>(accounts: &'a [Account], id: &str) -> Option<&'a Account> {
    accounts.iter().find(|account| account.id() == id)
}

pub fn sort_accounts(accounts: &mut [Account]) {
    accounts.sort_by(|left, right| {
        normalize_email(left.email())
            .cmp(&normalize_email(right.email()))
            .then_with(|| left.id().cmp(right.id()))
    });
}

fn read_account_metadata(dir: &Path) -> Result<Option<AuthUser>, AuthError> {
    let path = dir.join(ACCOUNT_FILE_NAME);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(serde_json::from_slice(&bytes).ok())
}

fn write_account_metadata(dir: &Path, user: &AuthUser) -> Result<(), AuthError> {
    let path = dir.join(ACCOUNT_FILE_NAME);
    let json = serde_json::to_vec_pretty(user)?;
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, json)?;
    set_mode(&tmp_path, 0o600)?;

    if path.exists() {
        fs::remove_file(&path)?;
    }
    fs::rename(&tmp_path, &path)?;
    set_mode(&path, 0o600)?;
    Ok(())
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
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
    use crate::auth::SESSION_COOKIE_NAME;
    use crate::auth::now_unix_secs;

    fn user(id: &str, email: &str) -> AuthUser {
        AuthUser {
            id: id.to_string(),
            email: email.to_string(),
            created_at: 1_700_000_000,
        }
    }

    fn cookie(expires_at: i64) -> SessionCookie {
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
    fn saves_account_under_id_directory_and_lists_it() {
        let temp = tempfile::tempdir().unwrap();
        let store = AccountStore::new(temp.path().join("gollum"));
        let user = user("account-1", "Alice@Example.com");

        let account = store
            .save_account_session(user.clone(), cookie(now_unix_secs() + 3600))
            .unwrap();

        assert!(account.dir.ends_with(Path::new("accounts").join("account-1")));
        assert!(account.dir.join("account.json").exists());
        assert!(account.dir.join("cookies.json").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let accounts_dir_mode = fs::metadata(store.accounts_dir())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let account_dir_mode = fs::metadata(&account.dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(accounts_dir_mode, 0o700);
            assert_eq!(account_dir_mode, 0o700);
        }

        let accounts = store.list_active_accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].user, user);
        assert_eq!(accounts[0].dir, account.dir);

        assert_eq!(store.load_account("account-1").unwrap().unwrap().user, user);
        assert_eq!(
            store
                .find_by_email("  alice@example.com ")
                .unwrap()
                .unwrap()
                .id(),
            "account-1"
        );
    }

    #[test]
    fn lists_accounts_sorted_by_email_and_ignores_signed_out_accounts() {
        let temp = tempfile::tempdir().unwrap();
        let store = AccountStore::new(temp.path().join("gollum"));

        store
            .save_account_session(user("b", "bob@example.com"), cookie(now_unix_secs() + 60))
            .unwrap();
        store
            .save_account_session(user("a", "alice@example.com"), cookie(now_unix_secs() + 60))
            .unwrap();

        // An account directory without a cookie is not active.
        let signed_out = user("c", "carol@example.com");
        let dir = store.ensure_account_dir("c").unwrap();
        write_account_metadata(&dir, &signed_out).unwrap();
        fs::write(
            settings::account_settings_path(&dir),
            br#"{"theme":"dark"}"#,
        )
        .unwrap();

        let accounts = store.list_active_accounts().unwrap();
        let emails: Vec<&str> = accounts.iter().map(Account::email).collect();
        assert_eq!(emails, vec!["alice@example.com", "bob@example.com"]);
    }

    #[test]
    fn rejects_path_like_account_ids() {
        let store = AccountStore::new(PathBuf::from("/tmp/gollum"));
        assert!(store.account_dir("").is_none());
        assert!(store.account_dir(".").is_none());
        assert!(store.account_dir("..").is_none());
        assert!(store.account_dir("../escape").is_none());
        assert!(store.account_dir("a/b").is_none());
        assert!(store.account_dir("ok-id_123").is_some());

        let result = store.save_account_session(
            user("../escape", "evil@example.com"),
            cookie(now_unix_secs() + 60),
        );
        assert!(result.is_err());
    }

    #[test]
    fn updates_user_metadata_without_losing_session() {
        let temp = tempfile::tempdir().unwrap();
        let store = AccountStore::new(temp.path().join("gollum"));
        let existing = user("account-1", "old@example.com");
        store
            .save_account_session(existing, cookie(now_unix_secs() + 60))
            .unwrap();

        let updated = user("account-1", "new@example.com");
        let account = store.update_account_user(updated.clone()).unwrap();
        assert_eq!(account.user, updated);

        let loaded = store.load_account("account-1").unwrap().unwrap();
        assert_eq!(loaded.user, updated);
        assert!(loaded.dir.join("cookies.json").exists());
    }

    #[test]
    fn migrates_legacy_cookie_and_settings_into_account_directory() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("gollum");
        let store = AccountStore::new(data_dir.clone());
        let legacy_cookie = cookie(now_unix_secs() + 3600);

        let legacy_cookies = SessionCookieStore::new(data_dir.clone()).unwrap();
        legacy_cookies.set(legacy_cookie.clone()).unwrap();
        fs::write(
            data_dir.join("settings.json"),
            br#"{"theme":"dark"}"#,
        )
        .unwrap();

        let migrated_user = user("0e79032e-6a37-491e-878e-82c9ab9567ce", "me@example.com");
        let account = store
            .migrate_legacy_session(migrated_user.clone(), legacy_cookie)
            .unwrap();

        assert_eq!(account.user, migrated_user);
        assert_eq!(
            account.settings_path(),
            account.dir.join("settings.json")
        );
        assert_eq!(
            load_theme_from(&account.settings_path()),
            Some("dark".to_string())
        );
        assert!(account.dir.join("cookies.json").exists());
        assert!(!data_dir.join("cookies.json").exists());
        assert!(!data_dir.join("settings.json").exists());
    }

    #[test]
    fn migration_does_not_overwrite_existing_account_settings() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("gollum");
        let store = AccountStore::new(data_dir.clone());
        let migrated_user = user("account-1", "me@example.com");
        let account = store
            .save_account_session(
                migrated_user.clone(),
                cookie(now_unix_secs() + 3600),
            )
            .unwrap();
        fs::write(account.settings_path(), br#"{"theme":"light"}"#).unwrap();

        let legacy_cookies = SessionCookieStore::new(data_dir.clone()).unwrap();
        legacy_cookies
            .set(cookie(now_unix_secs() + 3600))
            .unwrap();
        fs::write(
            data_dir.join("settings.json"),
            br#"{"theme":"dark"}"#,
        )
        .unwrap();

        let migrated = store
            .migrate_legacy_session(
                migrated_user,
                cookie(now_unix_secs() + 3600),
            )
            .unwrap();
        assert_eq!(
            load_theme_from(&migrated.settings_path()),
            Some("light".to_string())
        );
        assert!(!data_dir.join("settings.json").exists());
        assert!(!data_dir.join("cookies.json").exists());
    }

    fn load_theme_from(path: &Path) -> Option<String> {
        fs::read_to_string(path)
            .ok()
            .and_then(|contents| serde_json::from_str::<serde_json::Value>(&contents).ok())
            .and_then(|value| value.get("theme")?.as_str().map(str::to_string))
    }
}
