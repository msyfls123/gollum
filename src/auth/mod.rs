mod client;
mod cookie;
mod error;
mod store;

pub use client::{AuthClient, AuthUser, LoginResponse, LogoutResponse, MeResponse, SessionInfo};
pub use cookie::{SESSION_COOKIE_NAME, SessionCookie};
pub use error::AuthError;
pub use store::{SessionCookieStore, default_app_data_dir};
#[cfg(test)]
pub(crate) use store::now_unix_secs;

pub const DEFAULT_BASE_URL: &str = "https://login.ebichu.cc";
