use std::collections::VecDeque;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use gollum_auth::auth::{SESSION_COOKIE_NAME, SessionCookie};
use gollum_call::gollum_room_protocol::{
    CreateRoomRequest, ClientMessage, JoinResponse, SignalData,
};
use gollum_call::{
    ConnectionState, ReconnectPolicy, RoomClientConfig, RoomError, RoomEvent, RoomHttpClient,
    RoomSession, RoomSessionConfig, RoomSnapshot,
};
use reqwest::Url;
use serde_json::{Value, json};
use tokio::net::TcpListener as TokioTcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{
    ErrorResponse, Request as WsRequest, Response as WsResponse,
};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::{WebSocketStream, accept_hdr_async};

const TEST_TOKEN: &str = "test-token";
const TEST_COOKIE_HEADER: &str = "__Secure-ebichu_session=test-token";
const ROOM_ID: &str = "Ab3xK9mQ2pLz";

fn test_cookie() -> SessionCookie {
    SessionCookie {
        name: SESSION_COOKIE_NAME.to_string(),
        value: TEST_TOKEN.to_string(),
        domain: None,
        path: "/".to_string(),
        secure: false,
        http_only: true,
        same_site: Some("Lax".to_string()),
        expires_at: i64::MAX,
    }
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("gollum-room-protocol")
        .join("protocol")
        .join("room")
        .join("v1")
        .join("fixtures")
        .join(name)
}

fn fixture_text(name: &str) -> String {
    fs::read_to_string(fixture_path(name))
        .unwrap_or_else(|error| panic!("failed to read fixture {name}: {error}"))
}

fn fixture_json(name: &str) -> Value {
    serde_json::from_str(&fixture_text(name))
        .unwrap_or_else(|error| panic!("failed to parse fixture {name}: {error}"))
}

fn test_client_config(http: &Url, ws: &Url) -> RoomClientConfig {
    let mut config = RoomClientConfig::with_ws_base_url(
        http.clone(),
        ws.clone(),
        Some(test_cookie()),
    );
    config.request_timeout = Duration::from_secs(5);
    config
}

fn test_session_config(http: &Url, ws: &Url) -> RoomSessionConfig {
    RoomSessionConfig {
        client: test_client_config(http, ws),
        reconnect: ReconnectPolicy {
            initial_delay: Duration::from_millis(20),
            max_delay: Duration::from_millis(80),
            max_attempts: Some(5),
        },
    }
}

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
}

struct FakeHttpServer {
    base_url: Url,
    requests: mpsc::UnboundedReceiver<RecordedRequest>,
    _thread: thread::JoinHandle<()>,
}

impl FakeHttpServer {
    fn start(responses: Vec<FakeResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake HTTP server");
        let address = listener.local_addr().expect("local address");
        let base_url = Url::parse(&format!("http://{address}")).expect("parse base URL");
        let (sender, requests) = mpsc::unbounded_channel();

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

    async fn next_request(&mut self) -> RecordedRequest {
        tokio::time::timeout(Duration::from_secs(5), self.requests.recv())
            .await
            .expect("timed out waiting for HTTP request")
            .expect("HTTP request channel closed")
    }

    async fn assert_no_request(&mut self) {
        if let Ok(Some(request)) =
            tokio::time::timeout(Duration::from_millis(150), self.requests.recv()).await
        {
            panic!("unexpected extra HTTP request: {request:?}");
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
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();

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
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        429 => "Too Many Requests",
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

struct AcceptedWs {
    path: String,
    headers: Vec<(String, String)>,
    socket: WebSocketStream<tokio::net::TcpStream>,
}

impl AcceptedWs {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    async fn send_json(&mut self, value: Value) {
        self.socket
            .send(Message::text(value.to_string()))
            .await
            .expect("send WS JSON");
    }

    async fn recv_client_json(&mut self) -> Value {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(5), self.socket.next())
                .await
                .expect("timed out waiting for client WS message")
                .expect("client WS stream ended")
                .expect("client WS message error");
            match message {
                Message::Text(text) => {
                    return serde_json::from_str(text.as_str()).expect("client JSON");
                }
                Message::Ping(payload) => {
                    self.socket
                        .send(Message::Pong(payload))
                        .await
                        .expect("send pong");
                }
                Message::Close(frame) => panic!("unexpected client close: {frame:?}"),
                _ => {}
            }
        }
    }

    async fn close_with_code(mut self, code: u16) {
        let frame = CloseFrame {
            code: CloseCode::from(code),
            reason: "".into(),
        };
        let _ = self.socket.close(Some(frame)).await;
    }
}

struct FakeWsServer {
    url: Url,
    connections: mpsc::UnboundedReceiver<AcceptedWs>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeWsServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeWsServer {
    async fn start() -> Self {
        let listener = TokioTcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake WS server");
        let address = listener.local_addr().expect("local address");
        let url = Url::parse(&format!("ws://{address}")).expect("parse WS URL");
        let (sender, connections) = mpsc::unbounded_channel();

        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let sender = sender.clone();
                tokio::spawn(async move {
                    let captured: Arc<Mutex<Option<(String, Vec<(String, String)>)>>> =
                        Arc::new(Mutex::new(None));
                    let captured_callback = Arc::clone(&captured);
                    let accepted = accept_hdr_async(
                        stream,
                        move |request: &WsRequest, response: WsResponse| {
                            let path = request.uri().path().to_string();
                            let headers = request
                                .headers()
                                .iter()
                                .map(|(name, value)| {
                                    (
                                        name.as_str().to_string(),
                                        value.to_str().unwrap_or_default().to_string(),
                                    )
                                })
                                .collect();
                            *captured_callback.lock().expect("lock captured headers") =
                                Some((path, headers));
                            Ok::<_, ErrorResponse>(response)
                        },
                    )
                    .await;

                    if let Ok(socket) = accepted {
                        let (path, headers) = captured
                            .lock()
                            .expect("lock captured headers")
                            .take()
                            .expect("captured WS handshake");
                        let _ = sender.send(AcceptedWs {
                            path,
                            headers,
                            socket,
                        });
                    }
                });
            }
        });

        Self {
            url,
            connections,
            task,
        }
    }

    async fn next_connection(&mut self) -> AcceptedWs {
        tokio::time::timeout(Duration::from_secs(5), self.connections.recv())
            .await
            .expect("timed out waiting for WS connection")
            .expect("WS connection channel closed")
    }

    async fn assert_no_connection(&mut self) {
        if tokio::time::timeout(Duration::from_millis(150), self.connections.recv())
            .await
            .is_ok()
        {
            panic!("unexpected WS connection");
        }
    }
}

async fn wait_snapshot<F>(session: &RoomSession, mut predicate: F) -> RoomSnapshot
where
    F: FnMut(&RoomSnapshot) -> bool,
{
    let mut receiver = session.subscribe();
    let wait = async {
        loop {
            let snapshot = receiver.borrow_and_update().clone();
            if predicate(&snapshot) {
                return snapshot;
            }
            if receiver.changed().await.is_err() {
                panic!("session state channel closed");
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .expect("timed out waiting for snapshot")
}

async fn recv_until<F>(session: &mut RoomSession, mut predicate: F) -> RoomEvent
where
    F: FnMut(&RoomEvent) -> bool,
{
    let wait = async {
        loop {
            match session.recv().await {
                Some(event) => {
                    if predicate(&event) {
                        return event;
                    }
                }
                None => panic!("session event channel closed"),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .expect("timed out waiting for room event")
}

#[tokio::test]
async fn http_client_success_requests_and_cookie_headers() {
    let mut server = FakeHttpServer::start(vec![
        FakeResponse::json(200, &fixture_text("join-response.json")),
        FakeResponse::json(200, &fixture_text("room-list-response.json")),
        FakeResponse::json(201, &fixture_text("create-room-response.json")),
        FakeResponse::json(200, &fixture_text("turn-credentials.json")),
    ]);
    let config = RoomClientConfig::new(server.base_url.clone(), Some(test_cookie()))
        .expect("room client config");
    let client = RoomHttpClient::new(config).expect("room HTTP client");

    let joined = client
        .join_room(ROOM_ID, Some("room-password"))
        .await
        .expect("join room");
    assert_eq!(joined.room.id, ROOM_ID);
    assert_eq!(joined.participant.user_id, "user_456");
    let request = server.next_request().await;
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, format!("/api/rooms/{ROOM_ID}/join"));
    assert_eq!(request.header("cookie"), Some(TEST_COOKIE_HEADER));
    assert_eq!(
        request.header("origin"),
        Some(server.base_url.origin().ascii_serialization().as_str())
    );
    assert_eq!(
        serde_json::from_str::<Value>(&request.body).expect("join body"),
        json!({ "password": "room-password" })
    );

    let rooms = client.list_rooms().await.expect("list rooms");
    assert_eq!(rooms.len(), 1);
    assert_eq!(rooms[0].id, ROOM_ID);
    assert_eq!(rooms[0].participant_count, 1);
    let request = server.next_request().await;
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/api/rooms");
    assert_eq!(request.header("cookie"), Some(TEST_COOKIE_HEADER));

    let created = client
        .create_room(&CreateRoomRequest {
            name: "Test room".to_string(),
            max_participants: 3,
            password: None,
        })
        .await
        .expect("create room");
    assert_eq!(created.room.id, ROOM_ID);
    let request = server.next_request().await;
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/api/rooms");
    let body: Value = serde_json::from_str(&request.body).expect("create body");
    assert_eq!(body["name"], "Test room");
    assert_eq!(body["maxParticipants"], 3);
    assert!(body.get("password").is_none());

    let turn = client.turn_credentials().await.expect("turn credentials");
    assert_eq!(turn.username, "1798200000:user_456");
    assert_eq!(turn.ttl, 14400);
    let request = server.next_request().await;
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/api/turn-credentials");
    assert_eq!(request.header("cookie"), Some(TEST_COOKIE_HEADER));
}

#[tokio::test]
async fn http_error_mapping() {
    let mut server = FakeHttpServer::start(vec![
        FakeResponse::json(403, r#"{"code":"PASSWORD_REQUIRED","error":"密码必填"}"#),
        FakeResponse::json(403, r#"{"code":"INVALID_PASSWORD","error":"密码错误"}"#),
        FakeResponse::json(409, r#"{"code":"ROOM_FULL","error":"满了"}"#),
        FakeResponse::json(409, r#"{"code":"ROOM_CLOSED","error":"关闭"}"#),
        FakeResponse::json(401, r#"{"code":"UNAUTHORIZED","error":"未登录"}"#),
        FakeResponse::json(404, r#"{"code":"ROOM_NOT_FOUND","error":"不存在"}"#),
        FakeResponse::json(500, r#"{"error":"boom"}"#),
        FakeResponse::json(401, r#"{"error":"Unauthorized"}"#),
        FakeResponse::json(403, r#"{"code":"FORBIDDEN","error":"nope"}"#),
    ]);
    let config = RoomClientConfig::new(server.base_url.clone(), Some(test_cookie()))
        .expect("room client config");
    let client = RoomHttpClient::new(config).expect("room HTTP client");

    assert_eq!(
        client.join_room(ROOM_ID, None).await.unwrap_err(),
        RoomError::PasswordRequired
    );
    assert_eq!(
        client
            .join_room(ROOM_ID, Some("bad"))
            .await
            .unwrap_err(),
        RoomError::InvalidPassword
    );
    assert_eq!(
        client.join_room(ROOM_ID, None).await.unwrap_err(),
        RoomError::RoomFull
    );
    assert_eq!(
        client.join_room(ROOM_ID, None).await.unwrap_err(),
        RoomError::RoomClosed
    );
    assert_eq!(
        client.join_room(ROOM_ID, None).await.unwrap_err(),
        RoomError::Unauthorized
    );
    assert_eq!(
        client.join_room(ROOM_ID, None).await.unwrap_err(),
        RoomError::RoomNotFound
    );
    assert_eq!(
        client.join_room(ROOM_ID, None).await.unwrap_err(),
        RoomError::Server {
            status: 500,
            message: "boom".to_string()
        }
    );
    assert_eq!(
        client.turn_credentials().await.unwrap_err(),
        RoomError::Unauthorized
    );
    assert_eq!(
        client
            .create_room(&CreateRoomRequest {
                name: "x".to_string(),
                max_participants: 2,
                password: None,
            })
            .await
            .unwrap_err(),
        RoomError::Forbidden("nope".to_string())
    );

    for _ in 0..9 {
        let _ = server.next_request().await;
    }
}

async fn join_session(
    http: &mut FakeHttpServer,
    ws: &mut FakeWsServer,
) -> (RoomSession, AcceptedWs) {
    let session = RoomSession::spawn(test_session_config(&http.base_url, &ws.url))
        .expect("spawn room session");
    session
        .join(ROOM_ID, Some("room-password".to_string()))
        .await
        .expect("send join command");

    let request = http.next_request().await;
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, format!("/api/rooms/{ROOM_ID}/join"));
    assert_eq!(request.header("cookie"), Some(TEST_COOKIE_HEADER));

    let connection = ws.next_connection().await;
    assert_eq!(connection.path, format!("/api/rooms/{ROOM_ID}/ws"));
    assert_eq!(connection.header("cookie"), Some(TEST_COOKIE_HEADER));
    (session, connection)
}

#[tokio::test]
async fn session_join_events_commands_and_close() {
    let mut http = FakeHttpServer::start(vec![FakeResponse::json(
        200,
        &fixture_text("join-response.json"),
    )]);
    let mut ws = FakeWsServer::start().await;
    let (mut session, mut connection) = join_session(&mut http, &mut ws).await;

    connection.send_json(fixture_json("room-state.json")).await;
    let room_state_event = recv_until(&mut session, |event| {
        matches!(event, RoomEvent::RoomState(_))
    })
    .await;
    assert!(matches!(room_state_event, RoomEvent::RoomState(_)));

    let snapshot = wait_snapshot(&session, |snapshot| {
        snapshot.connection == ConnectionState::Connected
    })
    .await;
    assert_eq!(snapshot.room.as_ref().map(|room| room.id.as_str()), Some(ROOM_ID));
    assert_eq!(
        snapshot.self_participant.as_ref().map(|self_| self_.user_id.as_str()),
        Some("user_456")
    );
    assert_eq!(snapshot.participants.len(), 2);

    session.send_chat("  hello  ").await.expect("send chat");
    let sent = connection.recv_client_json().await;
    assert_eq!(sent, json!({ "type": "chat", "text": "hello" }));

    connection.send_json(fixture_json("chat-server.json")).await;
    let chat_event = recv_until(&mut session, |event| matches!(event, RoomEvent::Chat(_))).await;
    match chat_event {
        RoomEvent::Chat(message) => {
            assert_eq!(message.id, "uuid");
            assert_eq!(message.text, "大家好");
        }
        other => panic!("unexpected event: {other:?}"),
    }

    connection.send_json(fixture_json("chat-server.json")).await;
    connection.send_json(fixture_json("media-state-server.json")).await;
    let media_event = recv_until(&mut session, |event| {
        matches!(event, RoomEvent::MediaState { .. })
    })
    .await;
    assert_eq!(
        media_event,
        RoomEvent::MediaState {
            from: "user_456".to_string(),
            camera: true,
            microphone: false,
        }
    );
    let snapshot = session.snapshot();
    assert_eq!(snapshot.chat.len(), 1);
    assert_eq!(
        snapshot.remote_media.get("user_456"),
        Some(&gollum_call::RemoteMediaState {
            camera: true,
            microphone: false,
        })
    );

    connection
        .send_json(json!({
            "type": "participant-joined",
            "participant": {
                "userId": "user_789",
                "email": "carol@example.com",
                "role": "member",
                "joinOrder": 3,
                "joinedAt": "2026-12-23T01:02:00.000Z",
                "online": true
            }
        }))
        .await;
    let joined_event = recv_until(&mut session, |event| {
        matches!(event, RoomEvent::ParticipantJoined(_))
    })
    .await;
    match joined_event {
        RoomEvent::ParticipantJoined(participant) => {
            assert_eq!(participant.user_id, "user_789");
        }
        other => panic!("unexpected event: {other:?}"),
    }
    let snapshot = session.snapshot();
    assert_eq!(snapshot.participants.len(), 3);
    assert_eq!(
        snapshot
            .participants
            .iter()
            .map(|participant| participant.join_order)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );

    connection.send_json(fixture_json("signal-server.json")).await;
    let signal_event = recv_until(&mut session, |event| {
        matches!(event, RoomEvent::Signal { .. })
    })
    .await;
    match signal_event {
        RoomEvent::Signal { from, data } => {
            assert_eq!(from, "user_456");
            assert!(matches!(data, SignalData::IceCandidate { .. }));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    connection.send_json(fixture_json("quality-policy.json")).await;
    let quality_event = recv_until(&mut session, |event| {
        matches!(event, RoomEvent::QualityPolicy(_))
    })
    .await;
    match quality_event {
        RoomEvent::QualityPolicy(policy) => {
            assert_eq!(
                policy.max_resolution,
                gollum_call::gollum_room_protocol::QualityResolution::P480
            );
            assert_eq!(policy.relay_count, 3);
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert!(session.snapshot().quality.is_some());

    connection.send_json(fixture_json("admin-changed.json")).await;
    let admin_event = recv_until(&mut session, |event| {
        matches!(event, RoomEvent::AdminChanged { .. })
    })
    .await;
    match admin_event {
        RoomEvent::AdminChanged { admin_user_id, .. } => {
            assert_eq!(admin_user_id, "user_789");
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert_eq!(
        session
            .snapshot()
            .room
            .as_ref()
            .map(|room| room.admin_user_id.as_str()),
        Some("user_789")
    );

    connection
        .send_json(json!({
            "type": "participant-left",
            "userId": "user_789",
            "reason": "left",
            "newAdminUserId": "user_123"
        }))
        .await;
    let left_event = recv_until(&mut session, |event| {
        matches!(event, RoomEvent::ParticipantLeft { .. })
    })
    .await;
    match left_event {
        RoomEvent::ParticipantLeft {
            user_id,
            new_admin_user_id,
            ..
        } => {
            assert_eq!(user_id, "user_789");
            assert_eq!(new_admin_user_id.as_deref(), Some("user_123"));
        }
        other => panic!("unexpected event: {other:?}"),
    }
    let snapshot = session.snapshot();
    assert!(snapshot
        .participants
        .iter()
        .all(|participant| participant.user_id != "user_789"));
    assert_eq!(
        snapshot.room.as_ref().map(|room| room.admin_user_id.as_str()),
        Some("user_123")
    );

    session.set_admin("user_456").await.expect("set admin");
    assert_eq!(
        connection.recv_client_json().await,
        json!({ "type": "set-admin", "userId": "user_456" })
    );
    session
        .send_media_state(true, false)
        .await
        .expect("media state");
    assert_eq!(
        connection.recv_client_json().await,
        json!({ "type": "media-state", "camera": true, "microphone": false })
    );
    session.send_relay_state(true).await.expect("relay state");
    assert_eq!(
        connection.recv_client_json().await,
        json!({ "type": "relay-state", "relay": true })
    );
    session.ping(Some(42)).await.expect("ping");
    assert_eq!(
        connection.recv_client_json().await,
        json!({ "type": "ping", "ts": 42 })
    );
    session
        .send_signal(
            "user_123",
            SignalData::Offer {
                sdp: "v=0".to_string(),
            },
        )
        .await
        .expect("signal");
    assert_eq!(
        connection.recv_client_json().await,
        json!({
            "type": "signal",
            "to": "user_123",
            "data": { "kind": "offer", "sdp": "v=0" }
        })
    );
    session.close_room().await.expect("close room");
    assert_eq!(
        connection.recv_client_json().await,
        json!({ "type": "close-room" })
    );

    connection
        .send_json(json!({ "type": "future-message", "foo": "bar" }))
        .await;
    connection.send_json(json!({ "type": "pong", "ts": 43 })).await;
    let pong_event = recv_until(&mut session, |event| matches!(event, RoomEvent::Pong { .. })).await;
    assert_eq!(pong_event, RoomEvent::Pong { ts: Some(43) });
    assert_eq!(session.snapshot().connection, ConnectionState::Connected);

    connection.send_json(fixture_json("room-closed.json")).await;
    let closed_event = recv_until(&mut session, |event| {
        matches!(event, RoomEvent::RoomClosed { .. })
    })
    .await;
    match closed_event {
        RoomEvent::RoomClosed {
            reason,
            closed_by,
            closed_at,
        } => {
            assert_eq!(
                reason,
                gollum_call::gollum_room_protocol::CloseReason::AdminClosed
            );
            assert_eq!(closed_by.as_deref(), Some("user_123"));
            assert_eq!(closed_at, "2026-12-23T01:00:00.000Z");
        }
        other => panic!("unexpected event: {other:?}"),
    }
    let snapshot = wait_snapshot(&session, |snapshot| {
        snapshot.connection == ConnectionState::Closed
    })
    .await;
    assert_eq!(
        snapshot.closed_reason,
        Some(gollum_call::gollum_room_protocol::CloseReason::AdminClosed)
    );

    session.shutdown().await;
}

#[tokio::test]
async fn session_leave_sends_leave_and_resets_snapshot() {
    let mut http = FakeHttpServer::start(vec![FakeResponse::json(
        200,
        &fixture_text("join-response.json"),
    )]);
    let mut ws = FakeWsServer::start().await;
    let (mut session, mut connection) = join_session(&mut http, &mut ws).await;

    connection.send_json(fixture_json("room-state.json")).await;
    recv_until(&mut session, |event| matches!(event, RoomEvent::RoomState(_))).await;

    session.leave().await.expect("leave");
    assert_eq!(
        connection.recv_client_json().await,
        json!({ "type": "leave" })
    );
    let left_event =
        recv_until(&mut session, |event| matches!(event, RoomEvent::Left)).await;
    assert_eq!(left_event, RoomEvent::Left);
    let snapshot = session.snapshot();
    assert_eq!(snapshot.connection, ConnectionState::Idle);
    assert!(snapshot.room.is_none());
    assert!(snapshot.participants.is_empty());

    drop(connection);
    session.shutdown().await;
}

#[tokio::test]
async fn session_reconnects_with_backoff_without_rejoining_http() {
    let mut http = FakeHttpServer::start(vec![FakeResponse::json(
        200,
        &fixture_text("join-response.json"),
    )]);
    let mut ws = FakeWsServer::start().await;
    let (mut session, mut first_connection) = join_session(&mut http, &mut ws).await;

    first_connection
        .send_json(fixture_json("room-state.json"))
        .await;
    recv_until(&mut session, |event| matches!(event, RoomEvent::RoomState(_))).await;

    drop(first_connection);
    recv_until(&mut session, |event| {
        matches!(event, RoomEvent::ConnectionState(ConnectionState::Reconnecting))
    })
    .await;

    let mut second_connection = ws.next_connection().await;
    assert_eq!(
        second_connection.path,
        format!("/api/rooms/{ROOM_ID}/ws")
    );
    assert_eq!(
        second_connection.header("cookie"),
        Some(TEST_COOKIE_HEADER)
    );
    second_connection
        .send_json(fixture_json("room-state.json"))
        .await;
    recv_until(&mut session, |event| matches!(event, RoomEvent::RoomState(_))).await;

    let snapshot = wait_snapshot(&session, |snapshot| {
        snapshot.connection == ConnectionState::Connected
    })
    .await;
    assert_eq!(snapshot.reconnect_attempt, 0);
    http.assert_no_request().await;

    drop(second_connection);
    session.shutdown().await;
}

async fn run_fatal_close_code_case(code: u16, expected_error: RoomError) {
    let mut http = FakeHttpServer::start(vec![FakeResponse::json(
        200,
        &fixture_text("join-response.json"),
    )]);
    let mut ws = FakeWsServer::start().await;
    let mut session = RoomSession::spawn(test_session_config(&http.base_url, &ws.url))
        .expect("spawn room session");
    session
        .join(ROOM_ID, Some("room-password".to_string()))
        .await
        .expect("send join");
    let _request = http.next_request().await;
    let connection = ws.next_connection().await;

    connection.close_with_code(code).await;

    let event = recv_until(&mut session, |event| matches!(event, RoomEvent::Error(_))).await;
    match event {
        RoomEvent::Error(error) => assert_eq!(error, expected_error, "close code {code}"),
        other => panic!("unexpected event for close code {code}: {other:?}"),
    }
    let snapshot = wait_snapshot(&session, |snapshot| {
        snapshot.connection == ConnectionState::Closed
    })
    .await;
    assert_eq!(snapshot.last_error, Some(expected_error));
    session.shutdown().await;
}

#[tokio::test]
async fn session_stops_on_non_retriable_close_codes() {
    run_fatal_close_code_case(4001, RoomError::RoomClosed).await;
    run_fatal_close_code_case(4004, RoomError::Unauthorized).await;
    run_fatal_close_code_case(4005, RoomError::Replaced).await;
    run_fatal_close_code_case(4003, RoomError::Left).await;
}

#[tokio::test]
async fn session_join_http_error_does_not_open_websocket() {
    let mut http = FakeHttpServer::start(vec![FakeResponse::json(
        403,
        r#"{"code":"INVALID_PASSWORD","error":"房间密码不正确"}"#,
    )]);
    let mut ws = FakeWsServer::start().await;
    let mut session = RoomSession::spawn(test_session_config(&http.base_url, &ws.url))
        .expect("spawn room session");

    session
        .join(ROOM_ID, Some("wrong".to_string()))
        .await
        .expect("queue join");
    let _request = http.next_request().await;

    let event = recv_until(&mut session, |event| matches!(event, RoomEvent::Error(_))).await;
    assert_eq!(event, RoomEvent::Error(RoomError::InvalidPassword));
    let snapshot = session.snapshot();
    assert_eq!(snapshot.connection, ConnectionState::Idle);
    assert!(snapshot.room.is_none());
    assert_eq!(snapshot.last_error, Some(RoomError::InvalidPassword));

    ws.assert_no_connection().await;
    session.shutdown().await;
}

#[tokio::test]
async fn session_validates_local_input() {
    let http = FakeHttpServer::start(Vec::new());
    let ws = FakeWsServer::start().await;
    let session = RoomSession::spawn(test_session_config(&http.base_url, &ws.url))
        .expect("spawn room session");

    assert_eq!(
        session.join("   ", None).await.unwrap_err(),
        RoomError::InvalidInput("Room id cannot be empty".to_string())
    );
    assert_eq!(
        session.send_chat("   ").await.unwrap_err(),
        RoomError::InvalidInput("Chat message cannot be empty".to_string())
    );
    assert_eq!(
        session
            .send_chat("x".repeat(2001))
            .await
            .unwrap_err(),
        RoomError::InvalidInput("Chat message cannot exceed 2000 characters".to_string())
    );
    assert_eq!(
        session.set_admin("  ").await.unwrap_err(),
        RoomError::InvalidInput("User id cannot be empty".to_string())
    );
    assert_eq!(
        session
            .send_signal(
                "  ",
                SignalData::Offer {
                    sdp: "v=0".to_string()
                }
            )
            .await
            .unwrap_err(),
        RoomError::InvalidInput("Signal target cannot be empty".to_string())
    );

    session.shutdown().await;
}

#[tokio::test]
async fn protocol_types_are_reachable_from_call_crate() {
    let response: JoinResponse =
        serde_json::from_str(&fixture_text("join-response.json")).expect("join response");
    assert_eq!(response.room.id, ROOM_ID);
    let message: ClientMessage = serde_json::from_str(r#"{"type":"leave"}"#).expect("leave");
    assert_eq!(message, ClientMessage::Leave);
}
