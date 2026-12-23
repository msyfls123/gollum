use std::sync::Arc;

use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{ACCEPT, COOKIE, ORIGIN};
use reqwest::{Method, Url};

use crate::auth::{AuthError, SessionCookie, SessionCookieStore};

/// Shared HTTP client used for every project request.
///
/// It attaches the current ebichu session cookie when the target host is
/// covered by the cookie and sets `Origin` for unsafe methods (required by the
/// login worker's CSRF middleware).
#[derive(Clone)]
pub struct ApiClient {
    base_url: Url,
    cookies: Arc<SessionCookieStore>,
    http: Client,
}

impl ApiClient {
    pub fn new(base_url: Url, cookies: Arc<SessionCookieStore>, http: Client) -> Self {
        Self {
            base_url,
            cookies,
            http,
        }
    }

    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    pub fn cookie_store(&self) -> &Arc<SessionCookieStore> {
        &self.cookies
    }

    pub fn http(&self) -> &Client {
        &self.http
    }

    pub fn resolve_url(&self, input: &str) -> Result<Url, AuthError> {
        let url = if input.contains("://") {
            Url::parse(input)
        } else {
            self.base_url.join(input)
        };
        url.map_err(|error| AuthError::InvalidUrl(error.to_string()))
    }

    pub fn request_builder(&self, method: Method, input: &str) -> Result<RequestBuilder, AuthError> {
        let url = self.resolve_url(input)?;
        let mut request = self
            .http
            .request(method.clone(), url.clone())
            .header(ACCEPT, "application/json");

        if let Some(cookie) = self.cookies.cookie() {
            if should_attach_cookie(&cookie, &url, &self.base_url) {
                request = request.header(COOKIE, cookie.header_value());
            }
        }

        if !method.is_safe() {
            request = request.header(ORIGIN, url.origin().ascii_serialization());
        }

        Ok(request)
    }

    pub fn send(&self, method: Method, input: &str) -> Result<Response, AuthError> {
        Ok(self.request_builder(method, input)?.send()?)
    }
}

fn should_attach_cookie(cookie: &SessionCookie, url: &Url, base_url: &Url) -> bool {
    if cookie.secure && url.scheme() != "https" {
        return false;
    }

    let Some(host) = url.host_str() else {
        return false;
    };

    if cookie.domain.is_some() {
        if !cookie.matches_domain(host) {
            return false;
        }
    } else {
        let host_matches = base_url
            .host_str()
            .is_some_and(|base_host| host.eq_ignore_ascii_case(base_host));
        if !host_matches {
            return false;
        }
    }

    url.path().starts_with(&cookie.path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_cookie_is_not_sent_over_http() {
        let base = Url::parse("https://login.ebichu.cc").unwrap();
        let cookie = SessionCookie {
            name: crate::auth::SESSION_COOKIE_NAME.to_string(),
            value: "token".to_string(),
            domain: Some("ebichu.cc".to_string()),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            same_site: Some("Lax".to_string()),
            expires_at: i64::MAX,
        };
        let http_url = Url::parse("http://login.ebichu.cc/api/me").unwrap();
        let https_url = Url::parse("https://login.ebichu.cc/api/me").unwrap();
        assert!(!should_attach_cookie(&cookie, &http_url, &base));
        assert!(should_attach_cookie(&cookie, &https_url, &base));
    }

    #[test]
    fn domain_cookie_is_scoped_to_ebichu_hosts() {
        let base = Url::parse("https://login.ebichu.cc").unwrap();
        let cookie = SessionCookie {
            name: crate::auth::SESSION_COOKIE_NAME.to_string(),
            value: "token".to_string(),
            domain: Some("ebichu.cc".to_string()),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            same_site: Some("Lax".to_string()),
            expires_at: i64::MAX,
        };
        assert!(should_attach_cookie(
            &cookie,
            &Url::parse("https://ebichu.cc/").unwrap(),
            &base
        ));
        assert!(should_attach_cookie(
            &cookie,
            &Url::parse("https://editor.ebichu.cc/api").unwrap(),
            &base
        ));
        assert!(!should_attach_cookie(
            &cookie,
            &Url::parse("https://evil.example.com/").unwrap(),
            &base
        ));
    }
}
