use thiserror::Error;

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("A valid e-mail address is required")]
    InvalidEmail,
    #[error("Password must be at least 8 characters")]
    WeakPassword,
    #[error("E-mail is already registered")]
    EmailTaken,
    #[error("Invalid e-mail or password")]
    InvalidCredentials,
    #[error("Session is missing or expired")]
    InvalidSession,
    #[error("Forbidden origin")]
    ForbiddenOrigin,
    #[error("Invalid URL: {0}")]
    InvalidUrl(String),
    #[error("Network error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("Cookie storage error: {0}")]
    Storage(#[from] std::io::Error),
    #[error("Invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Protocol error: {0}")]
    Protocol(String),
    #[error("Unexpected status {status}: {message}")]
    Unexpected { status: u16, message: String },
}
