use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gollum::accounts::{AccountStore, LegacyMigration};
use gollum::auth::{
    AuthClient, AuthError, SESSION_COOKIE_NAME, SessionCookie, SessionCookieStore,
};
use reqwest::{Method, Url};

const TEST_TOKEN: &str = "test-token";
const TEST_COOKIE_HEADER: &str = "__Secure-ebichu_session=test-token";

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Debug, Clone)]
struct FakeResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl FakeResponse {
    fn json(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: body.to_string(),
        }
    }

    fn json_with_header(status: u16, body: &str, name: &str, value: &str) -> Self {
        let mut response = Self::json(status, body);
        response
            .headers
            .push((name.to_string(), value.to_string()));
        response
    }
}

struct FakeServer {
    base_url: Url,
    requests: Receiver<RecordedRequest>,
    _thread: thread::JoinHandle<()>,
}

impl FakeServer {
    fn start(responses: Vec<FakeResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake server");
        let address = listener.local_addr().expect("local address");
        let base_url = Url::parse(&format!("http://{address}")).expect("parse base url");
        let (sender, requests) = mpsc::channel();

        let thread = thread::spawn(move || {
            let mut responses = VecDeque::from(responses);
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let Some(request) = read_request(&mut stream) else {
                    continue;
                };
                let _ = sender.send(request);

                let response = responses.pop_front().unwrap_or_else(|| {
                    FakeResponse::json(500, r#"{"error":"no scripted response"}"#)
                });
                let _ = write_response(&mut stream, &response);
                if responses.is_empty() {
                    break;
                }
            }
        });

        Self {
            base_url,
            requests,
            _thread: thread,
        }
    }

    fn next_request(&self) -> RecordedRequest {
        self.requests
            .recv_timeout(Duration::from_secs(5))
            .expect("expected a request")
    }

    fn assert_no_request(&self) {
        match self.requests.recv_timeout(Duration::from_millis(200)) {
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {}
            Ok(request) => panic!("unexpected request: {request:?}"),
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
    };

    let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts.next().unwrap_or_default().to_string();
    let path = request_parts.next().unwrap_or_default().to_string();

    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_string();
            let value = value.trim().to_string();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse().unwrap_or(0);
            }
            headers.push((name, value));
        }
    }

    let body_start = header_end + 4;
    while buffer.len() < body_start + content_length {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let body_end = buffer.len().min(body_start + content_length);
    let body = String::from_utf8_lossy(&buffer[body_start..body_end]).to_string();

    Some(RecordedRequest {
        method,
        path,
        headers,
        body,
    })
}

fn write_response(stream: &mut TcpStream, response: &FakeResponse) -> std::io::Result<()> {
    let reason = match response.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        409 => "Conflict",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let mut head = format!("HTTP/1.1 {} {}\r\n", response.status, reason);
    for (name, value) in &response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        response.body.len()
    ));
    stream.write_all(head.as_bytes())?;
    stream.write_all(response.body.as_bytes())?;
    stream.flush()
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn user_json() -> &'static str {
    r#"{"id":"user_1","email":"alice@example.com","createdAt":1700000000}"#
}

fn auth_ok() -> FakeResponse {
    let body = format!(r#"{{"user":{}}}"#, user_json());
    FakeResponse::json_with_header(
        200,
        &body,
        "Set-Cookie",
        &format!("{SESSION_COOKIE_NAME}={TEST_TOKEN}; Path=/; HttpOnly; Max-Age=3600"),
    )
}

fn test_cookie() -> SessionCookie {
    SessionCookie {
        name: SESSION_COOKIE_NAME.to_string(),
        value: TEST_TOKEN.to_string(),
        domain: None,
        path: "/".to_string(),
        secure: false,
        http_only: true,
        same_site: Some("Lax".to_string()),
        expires_at: now_unix_secs() + 3600,
    }
}

#[test]
fn login_persists_cookie_and_me_sends_it() {
    let server = FakeServer::start(vec![
        auth_ok(),
        FakeResponse::json(
            200,
            &format!(
                r#"{{"user":{},"session":{{"expiresAt":1700003600}}}}"#,
                user_json()
            ),
        ),
    ]);
    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("gollum");
    let client = AuthClient::with_config(server.base_url.clone(), data_dir.clone()).unwrap();

    let user = client
        .login("alice@example.com", "password123")
        .expect("login should succeed");
    assert_eq!(user.id, "user_1");
    assert_eq!(user.email, "alice@example.com");
    assert_eq!(user.created_at, 1_700_000_000);
    assert!(client.is_authenticated());

    let login_request = server.next_request();
    assert_eq!(login_request.method, "POST");
    assert_eq!(login_request.path, "/api/login");
    assert_eq!(
        login_request.header("origin"),
        Some(server.base_url.origin().ascii_serialization().as_str())
    );
    assert_eq!(
        login_request.header("accept"),
        Some("application/json")
    );
    let body = serde_json::from_str::<serde_json::Value>(&login_request.body).unwrap();
    assert_eq!(body["email"], "alice@example.com");
    assert_eq!(body["password"], "password123");

    let cookie_path = data_dir.join("cookies.json");
    assert!(cookie_path.exists(), "cookies.json should be written");
    let stored: SessionCookie =
        serde_json::from_str(&std::fs::read_to_string(&cookie_path).unwrap()).unwrap();
    assert_eq!(stored.name, SESSION_COOKIE_NAME);
    assert_eq!(stored.value, TEST_TOKEN);
    assert_eq!(client.session_cookie(), Some(stored));

    let me = client.me().expect("me should succeed");
    assert_eq!(me.user.id, "user_1");
    assert_eq!(me.session.expires_at, 1_700_003_600);

    let me_request = server.next_request();
    assert_eq!(me_request.method, "GET");
    assert_eq!(me_request.path, "/api/me");
    assert_eq!(
        me_request.header("cookie"),
        Some(TEST_COOKIE_HEADER)
    );
    assert_eq!(me_request.header("origin"), None, "GET must not send Origin");
}

#[test]
fn register_uses_register_endpoint_and_persists_cookie() {
    let server = FakeServer::start(vec![auth_ok()]);
    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("gollum");
    let client = AuthClient::with_config(server.base_url.clone(), data_dir.clone()).unwrap();

    let user = client
        .register("bob@example.com", "password123")
        .expect("register should succeed");
    assert_eq!(user.email, "alice@example.com");
    assert!(data_dir.join("cookies.json").exists());

    let request = server.next_request();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/api/register");
    assert_eq!(
        request.header("origin"),
        Some(server.base_url.origin().ascii_serialization().as_str())
    );
    let body = serde_json::from_str::<serde_json::Value>(&request.body).unwrap();
    assert_eq!(body["email"], "bob@example.com");
}

#[test]
fn logout_sends_cookie_and_origin_and_removes_local_cookie() {
    let server = FakeServer::start(vec![
        auth_ok(),
        FakeResponse::json(200, r#"{"success":true}"#),
    ]);
    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("gollum");
    let client = AuthClient::with_config(server.base_url.clone(), data_dir.clone()).unwrap();

    client.login("alice@example.com", "password123").unwrap();
    let _ = server.next_request();

    client.logout().expect("logout should succeed");
    assert!(!client.is_authenticated());
    assert!(client.session_cookie().is_none());
    assert!(!data_dir.join("cookies.json").exists());

    let request = server.next_request();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/api/logout");
    assert_eq!(request.header("cookie"), Some(TEST_COOKIE_HEADER));
    assert_eq!(
        request.header("origin"),
        Some(server.base_url.origin().ascii_serialization().as_str())
    );
}

#[test]
fn logout_clears_local_cookie_even_when_server_fails() {
    let server = FakeServer::start(vec![
        auth_ok(),
        FakeResponse::json(500, r#"{"error":"internal error"}"#),
    ]);
    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("gollum");
    let client = AuthClient::with_config(server.base_url.clone(), data_dir.clone()).unwrap();

    client.login("alice@example.com", "password123").unwrap();
    let _ = server.next_request();

    let error = client.logout().expect_err("server failure should surface");
    assert!(matches!(error, AuthError::Unexpected { status: 500, .. }));
    assert!(client.session_cookie().is_none());
    assert!(!data_dir.join("cookies.json").exists());
}

#[test]
fn me_without_cookie_fails_without_a_network_request() {
    let server = FakeServer::start(Vec::new());
    let temp = tempfile::tempdir().unwrap();
    let client =
        AuthClient::with_config(server.base_url.clone(), temp.path().join("gollum")).unwrap();

    let error = client.me().expect_err("missing cookie should fail");
    assert!(matches!(error, AuthError::InvalidSession));
    server.assert_no_request();
}

#[test]
fn me_clears_cookie_when_server_rejects_session() {
    let server = FakeServer::start(vec![
        auth_ok(),
        FakeResponse::json(401, r#"{"error":"session expired"}"#),
    ]);
    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("gollum");
    let client = AuthClient::with_config(server.base_url.clone(), data_dir.clone()).unwrap();

    client.login("alice@example.com", "password123").unwrap();
    let _ = server.next_request();

    let error = client.me().expect_err("rejected session should fail");
    assert!(matches!(error, AuthError::InvalidSession));
    assert!(client.session_cookie().is_none());
    assert!(!data_dir.join("cookies.json").exists());

    let request = server.next_request();
    assert_eq!(request.header("cookie"), Some(TEST_COOKIE_HEADER));
}

#[test]
fn maps_documented_error_responses() {
    let cases: Vec<(&str, Method, u16, &str, fn(&AuthError) -> bool)> = vec![
        (
            "/api/register",
            Method::POST,
            400,
            r#"{"error":"Invalid email","code":"invalid-email"}"#,
            (|error| matches!(error, AuthError::InvalidEmail)) as fn(&AuthError) -> bool,
        ),
        (
            "/api/register",
            Method::POST,
            400,
            r#"{"error":"Password too weak","code":"weak-password"}"#,
            |error| matches!(error, AuthError::WeakPassword),
        ),
        (
            "/api/register",
            Method::POST,
            409,
            r#"{"error":"Email already registered","code":"email-taken"}"#,
            |error| matches!(error, AuthError::EmailTaken),
        ),
        (
            "/api/login",
            Method::POST,
            401,
            r#"{"error":"Invalid credentials","code":"invalid-credentials"}"#,
            |error| matches!(error, AuthError::InvalidCredentials),
        ),
        (
            "/api/login",
            Method::POST,
            403,
            r#"{"error":"Forbidden origin"}"#,
            |error| matches!(error, AuthError::ForbiddenOrigin),
        ),
        (
            "/api/login",
            Method::POST,
            401,
            r#"{"error":"Invalid session","code":"invalid-session"}"#,
            |error| matches!(error, AuthError::InvalidSession),
        ),
    ];

    for (path, method, status, body, predicate) in cases {
        let server = FakeServer::start(vec![FakeResponse::json(status, body)]);
        let temp = tempfile::tempdir().unwrap();
        let client =
            AuthClient::with_config(server.base_url.clone(), temp.path().join("gollum")).unwrap();

        let error = if path == "/api/login" {
            client.login("alice@example.com", "password123").unwrap_err()
        } else if path == "/api/register" {
            client.register("alice@example.com", "password123").unwrap_err()
        } else {
            unreachable!()
        };
        assert!(
            predicate(&error),
            "unexpected error for {path} {status}: {error:?}"
        );
        assert!(
            !client.is_authenticated(),
            "failed auth must not persist a cookie"
        );

        let request = server.next_request();
        assert_eq!(request.method, method.as_str());
        assert_eq!(request.path, path);
    }
}

#[test]
fn account_store_login_uses_me_id_and_cleans_pending_directory() {
    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("gollum");
    let login_body = r#"{"user":{"id":"login-temp-id","email":"alice@example.com","createdAt":1700000000}}"#;
    let me_body = r#"{"user":{"id":"canonical-id","email":"alice@example.com","createdAt":1700000000},"session":{"expiresAt":1700003600}}"#;
    let server = FakeServer::start(vec![
        FakeResponse::json_with_header(
            200,
            login_body,
            "Set-Cookie",
            &format!(
                "{SESSION_COOKIE_NAME}=test-token; Path=/; HttpOnly; Max-Age=3600"
            ),
        ),
        FakeResponse::json(200, me_body),
    ]);

    let store = AccountStore::new(data_dir.clone());
    let account = store
        .login(&server.base_url, "alice@example.com", "password123")
        .unwrap();

    assert_eq!(account.id(), "canonical-id");
    assert_eq!(account.email(), "alice@example.com");
    assert_eq!(
        account.dir,
        data_dir.join("accounts").join("canonical-id")
    );
    assert!(account.dir.join("account.json").exists());
    assert!(account.dir.join("cookies.json").exists());
    assert!(!data_dir.join("accounts").join("login-temp-id").exists());

    let login_request = server.next_request();
    assert_eq!(login_request.method, "POST");
    assert_eq!(login_request.path, "/api/login");
    let me_request = server.next_request();
    assert_eq!(me_request.method, "GET");
    assert_eq!(me_request.path, "/api/me");
    assert_eq!(me_request.header("cookie"), Some(TEST_COOKIE_HEADER));

    let leftover_pending = std::fs::read_dir(&data_dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(".pending-login"))
        .count();
    assert_eq!(leftover_pending, 0);
    assert_eq!(store.list_active_accounts().unwrap().len(), 1);
}

#[test]
fn account_store_migrates_legacy_session_using_me() {
    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("gollum");
    let legacy_store = SessionCookieStore::new(data_dir.clone()).unwrap();
    legacy_store
        .set(SessionCookie {
            name: SESSION_COOKIE_NAME.to_string(),
            value: TEST_TOKEN.to_string(),
            domain: None,
            path: "/".to_string(),
            secure: false,
            http_only: true,
            same_site: Some("Lax".to_string()),
            expires_at: now_unix_secs() + 3600,
        })
        .unwrap();
    std::fs::write(
        data_dir.join("settings.json"),
        br#"{"theme":"dark"}"#,
    )
    .unwrap();

    let me_body = r#"{"user":{"id":"0e79032e-6a37-491e-878e-82c9ab9567ce","email":"me@example.com","createdAt":1700000000},"session":{"expiresAt":1700003600}}"#;
    let server = FakeServer::start(vec![FakeResponse::json(200, me_body)]);

    let store = AccountStore::new(data_dir.clone());
    let migration = store.migrate_legacy(&server.base_url).unwrap();
    let LegacyMigration::Migrated(account) = migration else {
        panic!("expected a migrated account, got {migration:?}");
    };

    assert_eq!(account.id(), "0e79032e-6a37-491e-878e-82c9ab9567ce");
    assert_eq!(account.email(), "me@example.com");
    assert!(account.dir.join("cookies.json").exists());
    assert_eq!(
        std::fs::read_to_string(account.settings_path()).unwrap(),
        "{\"theme\":\"dark\"}"
    );
    assert!(!data_dir.join("cookies.json").exists());
    assert!(!data_dir.join("settings.json").exists());

    let request = server.next_request();
    assert_eq!(request.path, "/api/me");
    assert_eq!(request.header("cookie"), Some(TEST_COOKIE_HEADER));
}

#[test]
fn api_client_attaches_cookie_to_all_project_requests() {
    let server = FakeServer::start(vec![
        FakeResponse::json(200, r#"{"ok":true}"#),
        FakeResponse::json(200, r#"{"ok":true}"#),
    ]);
    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("gollum");
    let client = AuthClient::with_config(server.base_url.clone(), data_dir.clone()).unwrap();
    client.api().cookie_store().set(test_cookie()).unwrap();

    client
        .api()
        .send(Method::GET, "/api/projects")
        .expect("GET request should succeed");
    let get_request = server.next_request();
    assert_eq!(get_request.path, "/api/projects");
    assert_eq!(get_request.header("cookie"), Some(TEST_COOKIE_HEADER));
    assert_eq!(get_request.header("origin"), None);

    client
        .api()
        .send(Method::POST, "/api/projects")
        .expect("POST request should succeed");
    let post_request = server.next_request();
    assert_eq!(post_request.path, "/api/projects");
    assert_eq!(post_request.header("cookie"), Some(TEST_COOKIE_HEADER));
    assert_eq!(
        post_request.header("origin"),
        Some(server.base_url.origin().ascii_serialization().as_str())
    );
}
