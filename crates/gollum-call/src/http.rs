use std::time::Duration;

use gollum_auth::auth::SessionCookie;
use gollum_room_protocol::{
    CreateRoomRequest, CreateRoomResponse, JoinError, JoinRequest, JoinResponse, RoomListResponse,
    RoomSummary, TurnCredentials,
};
use reqwest::header::{ACCEPT, COOKIE, ORIGIN};
use reqwest::{Client, Method, Response, Url};

use crate::error::RoomError;

pub const DEFAULT_CALLROOM_HTTP_BASE_URL: &str = "https://dashboard.ebichu.cc";
pub const DEFAULT_CALLROOM_WS_BASE_URL: &str = "wss://dashboard.ebichu.cc";

#[derive(Clone, Debug)]
pub struct RoomClientConfig {
    pub http_base_url: Url,
    pub ws_base_url: Url,
    pub cookie: Option<SessionCookie>,
    pub request_timeout: Duration,
}

impl RoomClientConfig {
    pub fn production(cookie: Option<SessionCookie>) -> Self {
        Self {
            http_base_url: Url::parse(DEFAULT_CALLROOM_HTTP_BASE_URL)
                .expect("valid production CallRoom HTTP base URL"),
            ws_base_url: Url::parse(DEFAULT_CALLROOM_WS_BASE_URL)
                .expect("valid production CallRoom WebSocket base URL"),
            cookie,
            request_timeout: Duration::from_secs(30),
        }
    }

    pub fn new(http_base_url: Url, cookie: Option<SessionCookie>) -> Result<Self, RoomError> {
        let ws_base_url = derive_ws_base_url(&http_base_url)?;
        Ok(Self {
            http_base_url,
            ws_base_url,
            cookie,
            request_timeout: Duration::from_secs(30),
        })
    }

    pub fn with_ws_base_url(
        http_base_url: Url,
        ws_base_url: Url,
        cookie: Option<SessionCookie>,
    ) -> Self {
        Self {
            http_base_url,
            ws_base_url,
            cookie,
            request_timeout: Duration::from_secs(30),
        }
    }
}

pub fn derive_ws_base_url(http_base_url: &Url) -> Result<Url, RoomError> {
    let mut url = http_base_url.clone();
    let scheme = match http_base_url.scheme() {
        "https" => "wss",
        "http" => "ws",
        "wss" => "wss",
        "ws" => "ws",
        other => {
            return Err(RoomError::InvalidUrl(format!(
                "unsupported URL scheme for room WebSocket: {other}"
            )));
        }
    };
    url.set_scheme(scheme)
        .map_err(|_| RoomError::InvalidUrl("unable to derive WebSocket URL".to_string()))?;
    Ok(url)
}

fn build_url(base: &Url, segments: &[&str]) -> Result<Url, RoomError> {
    let mut url = base.clone();
    url.set_query(None);
    url.set_fragment(None);
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|_| RoomError::InvalidUrl("base URL cannot have a path".to_string()))?;
        path.clear();
        for segment in segments {
            path.push(segment);
        }
    }
    Ok(url)
}

fn is_secure_scheme(scheme: &str) -> bool {
    matches!(scheme, "https" | "wss")
}

pub(crate) fn cookie_header_for(
    cookie: &SessionCookie,
    url: &Url,
    base_url: &Url,
) -> Option<String> {
    if cookie.secure && !is_secure_scheme(url.scheme()) {
        return None;
    }

    let host = url.host_str()?;
    if cookie.domain.is_some() {
        if !cookie.matches_domain(host) {
            return None;
        }
    } else {
        let base_host = base_url.host_str()?;
        if !host.eq_ignore_ascii_case(base_host) {
            return None;
        }
    }

    url.path().starts_with(&cookie.path).then(|| cookie.header_value())
}

#[derive(Clone)]
pub struct RoomHttpClient {
    config: RoomClientConfig,
    client: Client,
}

impl RoomHttpClient {
    pub fn new(config: RoomClientConfig) -> Result<Self, RoomError> {
        let client = Client::builder()
            .timeout(config.request_timeout)
            .build()
            .map_err(RoomError::from)?;
        Ok(Self { config, client })
    }

    pub fn production(cookie: Option<SessionCookie>) -> Result<Self, RoomError> {
        Self::new(RoomClientConfig::production(cookie))
    }

    pub fn config(&self) -> &RoomClientConfig {
        &self.config
    }

    pub fn websocket_url(&self, room_id: &str) -> Result<Url, RoomError> {
        build_url(&self.config.ws_base_url, &["api", "rooms", room_id, "ws"])
    }

    pub(crate) fn cookie_header_for(&self, url: &Url) -> Option<String> {
        self.config
            .cookie
            .as_ref()
            .and_then(|cookie| cookie_header_for(cookie, url, &self.config.http_base_url))
    }

    fn api_url(&self, segments: &[&str]) -> Result<Url, RoomError> {
        build_url(&self.config.http_base_url, segments)
    }

    fn request_builder(&self, method: Method, url: Url) -> reqwest::RequestBuilder {
        let mut builder = self
            .client
            .request(method.clone(), url.clone())
            .header(ACCEPT, "application/json");

        if let Some(cookie) = self.cookie_header_for(&url) {
            builder = builder.header(COOKIE, cookie);
        }

        if !method.is_safe() {
            builder = builder.header(ORIGIN, url.origin().ascii_serialization());
        }

        builder
    }

    pub async fn list_rooms(&self) -> Result<Vec<RoomSummary>, RoomError> {
        let url = self.api_url(&["api", "rooms"])?;
        let response = self.request_builder(Method::GET, url).send().await?;
        let response = ensure_success(response).await?;
        let payload: RoomListResponse = response
            .json()
            .await
            .map_err(|error| RoomError::Json(error.to_string()))?;
        Ok(payload.rooms)
    }

    pub async fn create_room(
        &self,
        request: &CreateRoomRequest,
    ) -> Result<CreateRoomResponse, RoomError> {
        let url = self.api_url(&["api", "rooms"])?;
        let response = self
            .request_builder(Method::POST, url)
            .json(request)
            .send()
            .await?;
        let response = ensure_success(response).await?;
        response
            .json()
            .await
            .map_err(|error| RoomError::Json(error.to_string()))
    }

    pub async fn join_room(
        &self,
        room_id: &str,
        password: Option<&str>,
    ) -> Result<JoinResponse, RoomError> {
        let url = self.api_url(&["api", "rooms", room_id, "join"])?;
        let body = JoinRequest {
            password: password.map(str::to_string),
        };
        let response = self
            .request_builder(Method::POST, url)
            .json(&body)
            .send()
            .await?;
        let response = ensure_success(response).await?;
        response
            .json()
            .await
            .map_err(|error| RoomError::Json(error.to_string()))
    }

    pub async fn turn_credentials(&self) -> Result<TurnCredentials, RoomError> {
        let url = self.api_url(&["api", "turn-credentials"])?;
        let response = self.request_builder(Method::GET, url).send().await?;
        let response = ensure_success(response).await?;
        response
            .json()
            .await
            .map_err(|error| RoomError::Json(error.to_string()))
    }
}

async fn ensure_success(response: Response) -> Result<Response, RoomError> {
    if response.status().is_success() {
        return Ok(response);
    }

    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    Err(map_http_error(status, &body))
}

fn map_http_error(status: u16, body: &str) -> RoomError {
    if let Ok(error) = serde_json::from_str::<JoinError>(body) {
        return RoomError::from_code(&error.code, &error.error);
    }

    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        let code = value.get("code").and_then(|value| value.as_str());
        let error = value.get("error").and_then(|value| value.as_str());
        if let Some(code) = code {
            return RoomError::from_code(code, error.unwrap_or_default());
        }
        let message = error
            .filter(|message| !message.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("HTTP {status}"));
        return map_status(status, message);
    }

    let message = if body.trim().is_empty() {
        format!("HTTP {status}")
    } else {
        body.trim().to_string()
    };

    map_status(status, message)
}

fn map_status(status: u16, message: String) -> RoomError {
    match status {
        401 => RoomError::Unauthorized,
        403 => RoomError::Forbidden(message),
        404 => RoomError::RoomNotFound,
        429 => RoomError::RateLimited,
        _ => RoomError::Server { status, message },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(secure: bool, domain: Option<&str>) -> SessionCookie {
        SessionCookie {
            name: "__Secure-ebichu_session".to_string(),
            value: "token-abc".to_string(),
            domain: domain.map(str::to_string),
            path: "/".to_string(),
            secure,
            http_only: true,
            same_site: Some("Lax".to_string()),
            expires_at: i64::MAX,
        }
    }

    #[test]
    fn cookie_attaches_only_to_matching_hosts() {
        let base = Url::parse("https://dashboard.ebichu.cc").unwrap();
        let url = Url::parse("https://dashboard.ebichu.cc/api/rooms").unwrap();
        let cookie = cookie(true, Some("ebichu.cc"));
        assert_eq!(
            cookie_header_for(&cookie, &url, &base).as_deref(),
            Some("__Secure-ebichu_session=token-abc")
        );

        let evil = Url::parse("https://evil.example/api/rooms").unwrap();
        assert_eq!(cookie_header_for(&cookie, &evil, &base), None);
    }

    #[test]
    fn secure_cookie_is_not_attached_over_http_or_ws() {
        let base = Url::parse("http://127.0.0.1:8080").unwrap();
        let url = Url::parse("http://127.0.0.1:8080/api/rooms").unwrap();
        let cookie = cookie(true, None);
        assert_eq!(cookie_header_for(&cookie, &url, &base), None);

        let ws_url = Url::parse("ws://127.0.0.1:8080/api/rooms/x/ws").unwrap();
        assert_eq!(cookie_header_for(&cookie, &ws_url, &base), None);
    }

    #[test]
    fn insecure_test_cookie_attaches_to_loopback_but_not_other_hosts() {
        let base = Url::parse("http://127.0.0.1:8080").unwrap();
        let url = Url::parse("http://127.0.0.1:8080/api/rooms").unwrap();
        let cookie = cookie(false, None);
        assert!(cookie_header_for(&cookie, &url, &base).is_some());

        let other = Url::parse("http://localhost:8080/api/rooms").unwrap();
        assert_eq!(cookie_header_for(&cookie, &other, &base), None);
    }

    #[test]
    fn derives_websocket_urls() {
        let http = Url::parse("https://dashboard.ebichu.cc").unwrap();
        assert_eq!(
            derive_ws_base_url(&http).unwrap().as_str(),
            "wss://dashboard.ebichu.cc/"
        );

        let http = Url::parse("http://127.0.0.1:4323").unwrap();
        assert_eq!(
            derive_ws_base_url(&http).unwrap().as_str(),
            "ws://127.0.0.1:4323/"
        );
    }

    #[test]
    fn builds_encoded_room_paths() {
        let base = Url::parse("http://127.0.0.1:4323/prefix").unwrap();
        let url = build_url(&base, &["api", "rooms", "a b/c", "ws"]).unwrap();
        assert_eq!(
            url.as_str(),
            "http://127.0.0.1:4323/api/rooms/a%20b%2Fc/ws"
        );
    }
}
