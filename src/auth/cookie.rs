use serde::{Deserialize, Serialize};

pub const SESSION_COOKIE_NAME: &str = "__Secure-ebichu_session";
const DEFAULT_COOKIE_PATH: &str = "/";
const DEFAULT_MAX_AGE_SECONDS: i64 = 30 * 24 * 60 * 60;

fn default_path() -> String {
    DEFAULT_COOKIE_PATH.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCookie {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default = "default_path")]
    pub path: String,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub http_only: bool,
    #[serde(default)]
    pub same_site: Option<String>,
    pub expires_at: i64,
}

impl SessionCookie {
    /// Parses a single `Set-Cookie` header value.
    pub fn parse_set_cookie(header: &str, now: i64) -> Option<Self> {
        let mut parts = header.split(';').map(str::trim);
        let first = parts.next()?;
        let (name, value) = first.split_once('=')?;
        let name = name.trim();
        if name.is_empty() {
            return None;
        }

        let mut domain = None;
        let mut path = DEFAULT_COOKIE_PATH.to_string();
        let mut secure = false;
        let mut http_only = false;
        let mut same_site = None;
        let mut max_age = None;

        for part in parts {
            if part.is_empty() {
                continue;
            }
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            match key.to_ascii_lowercase().as_str() {
                "domain" => {
                    let normalized = value.trim().trim_start_matches('.').to_ascii_lowercase();
                    if !normalized.is_empty() {
                        domain = Some(normalized);
                    }
                }
                "path" if !value.is_empty() => path = value.to_string(),
                "max-age" => max_age = value.parse::<i64>().ok(),
                "secure" => secure = true,
                "httponly" => http_only = true,
                "samesite" if !value.is_empty() => same_site = Some(value.to_string()),
                _ => {}
            }
        }

        let expires_at = match max_age {
            Some(0) => now - 1,
            Some(seconds) if seconds > 0 => now + seconds,
            _ => now + DEFAULT_MAX_AGE_SECONDS,
        };

        Some(Self {
            name: name.to_string(),
            value: value.trim().to_string(),
            domain,
            path,
            secure,
            http_only,
            same_site,
            expires_at,
        })
    }

    pub fn is_expired(&self, now: i64) -> bool {
        self.expires_at <= now
    }

    pub fn header_value(&self) -> String {
        format!("{}={}", self.name, self.value)
    }

    pub fn matches_domain(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        match self.domain.as_deref() {
            Some(domain) => {
                let domain = domain.trim_start_matches('.').to_ascii_lowercase();
                host == domain || host.ends_with(&format!(".{domain}"))
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_production_session_cookie() {
        let now = 1_700_000_000;
        let cookie = SessionCookie::parse_set_cookie(
            "__Secure-ebichu_session=token-123; Max-Age=2592000; Domain=ebichu.cc; Path=/; HttpOnly; Secure; SameSite=Lax",
            now,
        )
        .expect("cookie should parse");

        assert_eq!(cookie.name, SESSION_COOKIE_NAME);
        assert_eq!(cookie.value, "token-123");
        assert_eq!(cookie.domain.as_deref(), Some("ebichu.cc"));
        assert_eq!(cookie.path, "/");
        assert!(cookie.secure);
        assert!(cookie.http_only);
        assert_eq!(cookie.same_site.as_deref(), Some("Lax"));
        assert_eq!(cookie.expires_at, now + 2_592_000);
        assert!(!cookie.is_expired(now));
        assert!(cookie.is_expired(now + 2_592_000));
        assert_eq!(cookie.header_value(), "__Secure-ebichu_session=token-123");
    }

    #[test]
    fn parses_host_only_and_deletion_cookies() {
        let now = 1_700_000_000;
        let host_only = SessionCookie::parse_set_cookie(
            "__Secure-ebichu_session=abc; Path=/; HttpOnly; Max-Age=3600",
            now,
        )
        .unwrap();
        assert_eq!(host_only.domain, None);
        assert!(!host_only.secure);
        assert!(!host_only.matches_domain("ebichu.cc"));

        let deletion = SessionCookie::parse_set_cookie(
            "__Secure-ebichu_session=; Max-Age=0; Domain=ebichu.cc; Path=/",
            now,
        )
        .unwrap();
        assert!(deletion.is_expired(now));
    }

    #[test]
    fn domain_matching_supports_subdomains() {
        let cookie = SessionCookie::parse_set_cookie(
            "__Secure-ebichu_session=abc; Domain=.ebichu.cc; Path=/; Max-Age=3600",
            0,
        )
        .unwrap();
        assert_eq!(cookie.domain.as_deref(), Some("ebichu.cc"));
        assert!(cookie.matches_domain("ebichu.cc"));
        assert!(cookie.matches_domain("login.ebichu.cc"));
        assert!(cookie.matches_domain("editor.ebichu.cc"));
        assert!(cookie.matches_domain("LOGIN.EBICHU.CC"));
        assert!(!cookie.matches_domain("evil-ebichu.cc"));
        assert!(!cookie.matches_domain("ebichu.cc.evil.com"));
    }

    #[test]
    fn rejects_malformed_cookie() {
        assert!(SessionCookie::parse_set_cookie("not-a-cookie", 0).is_none());
        assert!(SessionCookie::parse_set_cookie("=value; Path=/", 0).is_none());
    }
}
