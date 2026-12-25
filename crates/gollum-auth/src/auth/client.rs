use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use reqwest::blocking::{Client, Response};
use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode, Url};
use serde::{Deserialize, Serialize};

use crate::api::ApiClient;
use crate::auth::cookie::{SESSION_COOKIE_NAME, SessionCookie};
use crate::auth::default_app_data_dir;
use crate::auth::error::AuthError;
use crate::auth::store::{SessionCookieStore, now_unix_secs};
use crate::auth::DEFAULT_BASE_URL;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthUser {
    pub id: String,
    pub email: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MeResponse {
    pub user: AuthUser,
    pub session: SessionInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LoginResponse {
    pub user: AuthUser,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LogoutResponse {
    pub success: bool,
}

#[derive(Debug, Serialize)]
struct Credentials<'a> {
    email: &'a str,
    password: &'a str,
}

#[derive(Debug, Deserialize)]
struct ApiErrorBody {
    error: String,
    #[serde(default)]
    code: Option<String>,
}

pub struct AuthClient {
    api: ApiClient,
}

impl AuthClient {
    /// Creates a client for `https://login.ebichu.cc` using the default
    /// user data directory (`<data_dir>/gollum/cookies.json`).
    pub fn new() -> Result<Self, AuthError> {
        let data_dir = default_app_data_dir().ok_or_else(|| {
            AuthError::Protocol("unable to resolve the application data directory".into())
        })?;
        let base_url = Url::parse(DEFAULT_BASE_URL)
            .map_err(|error| AuthError::InvalidUrl(error.to_string()))?;
        Self::with_config(base_url, data_dir)
    }

    /// Creates a client with an explicit base URL and gollum data directory.
    pub fn with_config(base_url: Url, data_dir: PathBuf) -> Result<Self, AuthError> {
        let cookies = Arc::new(SessionCookieStore::new(data_dir)?);
        let http = Client::builder()
            .timeout(Duration::from_secs(30))
            .build()?;
        let api = ApiClient::new(base_url, cookies, http);
        Ok(Self { api })
    }

    pub fn api(&self) -> &ApiClient {
        &self.api
    }

    pub fn session_cookie(&self) -> Option<SessionCookie> {
        self.api.cookie_store().cookie()
    }

    pub fn is_authenticated(&self) -> bool {
        self.session_cookie().is_some()
    }

    pub fn login(&self, email: &str, password: &str) -> Result<AuthUser, AuthError> {
        self.authenticate(Method::POST, "/api/login", email, password)
    }

    pub fn register(&self, email: &str, password: &str) -> Result<AuthUser, AuthError> {
        self.authenticate(Method::POST, "/api/register", email, password)
    }

    fn authenticate(
        &self,
        method: Method,
        path: &str,
        email: &str,
        password: &str,
    ) -> Result<AuthUser, AuthError> {
        let body = Credentials { email, password };
        let response = self
            .api
            .request_builder(method, path)?
            .json(&body)
            .send()?;

        if !response.status().is_success() {
            return Err(map_error(response));
        }

        let cookie = extract_session_cookie(response.headers(), now_unix_secs()).ok_or_else(
            || AuthError::Protocol("auth response did not include a session cookie".into()),
        )?;
        let payload: LoginResponse = response.json()?;
        self.api.cookie_store().set(cookie)?;
        Ok(payload.user)
    }

    pub fn me(&self) -> Result<MeResponse, AuthError> {
        if self.api.cookie_store().cookie().is_none() {
            return Err(AuthError::InvalidSession);
        }

        let response = self.api.request_builder(Method::GET, "/api/me")?.send()?;
        if !response.status().is_success() {
            let error = map_error(response);
            if matches!(error, AuthError::InvalidSession) {
                // The server rejected the session; drop the stale cookie so
                // subsequent requests don't keep presenting it.
                self.api.cookie_store().clear()?;
            }
            return Err(error);
        }
        Ok(response.json()?)
    }

    pub fn logout(&self) -> Result<(), AuthError> {
        let request_result = (|| -> Result<(), AuthError> {
            let response = self
                .api
                .request_builder(Method::POST, "/api/logout")?
                .send()?;
            if !response.status().is_success() {
                return Err(map_error(response));
            }
            let _: LogoutResponse = response.json()?;
            Ok(())
        })();

        // Local credentials must be discarded even when the server is
        // unreachable or the session has already expired.
        let clear_result = self.api.cookie_store().clear();
        request_result?;
        clear_result?;
        Ok(())
    }
}

impl Default for AuthClient {
    fn default() -> Self {
        Self::new().expect("failed to create the default auth client")
    }
}

fn extract_session_cookie(headers: &HeaderMap, now: i64) -> Option<SessionCookie> {
    headers
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| SessionCookie::parse_set_cookie(value, now))
        .find(|cookie| cookie.name == SESSION_COOKIE_NAME)
}

fn map_error(response: Response) -> AuthError {
    let status = response.status();
    let body = response.text().unwrap_or_default();
    let parsed = serde_json::from_str::<ApiErrorBody>(&body).ok();

    if status == StatusCode::FORBIDDEN {
        return AuthError::ForbiddenOrigin;
    }

    if let Some(code) = parsed.as_ref().and_then(|payload| payload.code.as_deref()) {
        return match code {
            "invalid-email" => AuthError::InvalidEmail,
            "weak-password" => AuthError::WeakPassword,
            "email-taken" => AuthError::EmailTaken,
            "invalid-credentials" => AuthError::InvalidCredentials,
            "invalid-session" => AuthError::InvalidSession,
            _ => AuthError::Unexpected {
                status: status.as_u16(),
                message: parsed
                    .as_ref()
                    .map(|payload| payload.error.clone())
                    .unwrap_or_else(|| body.clone()),
            },
        };
    }

    if status == StatusCode::UNAUTHORIZED {
        return AuthError::InvalidSession;
    }

    let message = parsed
        .map(|payload| payload.error)
        .filter(|message| !message.is_empty())
        .unwrap_or(body);
    AuthError::Unexpected {
        status: status.as_u16(),
        message,
    }
}
