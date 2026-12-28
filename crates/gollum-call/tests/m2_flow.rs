use std::collections::VecDeque;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use futures_util::stream::SplitStream;
use futures_util::{SinkExt, StreamExt};
use gollum_auth::auth::{SESSION_COOKIE_NAME, SessionCookie};
use gollum_call::{
    CallMediaConfig, CallMediaSession, ConnectionState, ReconnectPolicy, RoomClientConfig,
    RoomError, RoomSessionConfig,
};
use gollum_media::codec::{OpusAudioDecoder, OpusAudioEncoder, Vp8Encoder};
use gollum_media::core::{
    AudioFrame, MediaTimestamp, PixelFormat, VideoCodec, VideoEncodingConfig, VideoFrame,
};
use gollum_media::webrtc::{
    IceCandidateInit as MediaIceCandidateInit, WebRtcConfig, WebRtcEvent, WebRtcPeer,
};
use reqwest::Url;
use serde_json::{Value, json};
use tokio::net::TcpListener as TokioTcpListener;
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{
    ErrorResponse, Request as WsRequest, Response as WsResponse,
};
use tokio_tungstenite::{WebSocketStream, accept_hdr_async};

const TEST_TOKEN: &str = "test-token";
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

fn test_room_config(http: &Url, ws: &Url) -> RoomSessionConfig {
    let mut client = RoomClientConfig::with_ws_base_url(
        http.clone(),
        ws.clone(),
        Some(test_cookie()),
    );
    client.request_timeout = Duration::from_secs(5);
    RoomSessionConfig {
        client,
        reconnect: ReconnectPolicy {
            initial_delay: Duration::from_millis(20),
            max_delay: Duration::from_millis(80),
            max_attempts: Some(5),
        },
    }
}

fn test_call_config(http: &Url, ws: &Url, local_video: bool) -> CallMediaConfig {
    let mut config = CallMediaConfig::loopback(test_room_config(http, ws));
    config.local_video = local_video;
    config.stats_interval = Duration::from_millis(40);
    config
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
}

#[derive(Debug, Clone)]
struct FakeResponse {
    status: u16,
    body: String,
}

impl FakeResponse {
    fn json(status: u16, body: &str) -> Self {
        Self {
            status,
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

                let response = responses
                    .pop_front()
                    .unwrap_or_else(|| FakeResponse::json(500, r#"{"error":"no scripted response"}"#));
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

    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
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

    Some(RecordedRequest { method, path })
}

fn write_response(stream: &mut TcpStream, response: &FakeResponse) -> std::io::Result<()> {
    let reason = match response.status {
        200 => "OK",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.status,
        reason,
        response.body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(response.body.as_bytes())?;
    stream.flush()
}

struct AcceptedWs {
    socket: WebSocketStream<tokio::net::TcpStream>,
}

impl AcceptedWs {
    async fn send_json(&mut self, value: Value) {
        self.socket
            .send(Message::text(value.to_string()))
            .await
            .expect("send WS JSON");
    }
}

struct FakeWsServer {
    url: Url,
    connections: mpsc::UnboundedReceiver<AcceptedWs>,
    task: JoinHandle<()>,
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
                    let accepted = accept_hdr_async(
                        stream,
                        move |_request: &WsRequest, response: WsResponse| {
                            Ok::<_, ErrorResponse>(response)
                        },
                    )
                    .await;
                    if let Ok(socket) = accepted {
                        let _ = sender.send(AcceptedWs { socket });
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
}

type ClientStream = SplitStream<WebSocketStream<tokio::net::TcpStream>>;

async fn wait_call_snapshot<F>(
    session: &CallMediaSession,
    mut predicate: F,
) -> gollum_call::CallSnapshot
where
    F: FnMut(&gollum_call::CallSnapshot) -> bool,
{
    let mut receiver = session.subscribe();
    let wait = async {
        loop {
            let snapshot = receiver.borrow_and_update().clone();
            if predicate(&snapshot) {
                return snapshot;
            }
            if receiver.changed().await.is_err() {
                panic!("call state channel closed");
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), wait)
        .await
        .expect("timed out waiting for call snapshot")
}

async fn next_client_message(stream: &mut ClientStream) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), stream.next())
            .await
            .expect("timed out waiting for client WS message")
            .expect("client WS stream ended")
            .expect("client WS error");
        match message {
            Message::Text(text) => {
                return serde_json::from_str(text.as_str()).expect("client JSON");
            }
            Message::Ping(_) | Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => continue,
            Message::Close(frame) => panic!("unexpected client close: {frame:?}"),
        }
    }
}

fn server_signal(from: &str, data: Value) -> Value {
    json!({
        "type": "signal",
        "from": from,
        "data": data,
    })
}

fn browser_ice_signal(from: &str, candidate: &MediaIceCandidateInit) -> Value {
    server_signal(
        from,
        json!({
            "kind": "ice-candidate",
            "candidate": {
                "candidate": candidate.candidate,
                "sdpMid": candidate.sdp_mid,
                "sdpMLineIndex": candidate.sdp_mline_index,
                "usernameFragment": candidate.username_fragment,
            }
        }),
    )
}

fn ice_candidate_from_json(data: &Value) -> MediaIceCandidateInit {
    let candidate = &data["candidate"];
    MediaIceCandidateInit {
        candidate: candidate["candidate"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        sdp_mid: candidate["sdpMid"].as_str().map(str::to_string),
        sdp_mline_index: candidate["sdpMLineIndex"]
            .as_u64()
            .and_then(|value| u16::try_from(value).ok()),
        username_fragment: candidate["usernameFragment"].as_str().map(str::to_string),
    }
}

fn test_frame(index: u32) -> VideoFrame {
    let width = 64u32;
    let height = 64u32;
    let mut data = vec![0u8; (width * height * 4) as usize];
    for pixel in data.chunks_exact_mut(4) {
        pixel[0] = (index as u8).wrapping_mul(3);
        pixel[1] = 128;
        pixel[2] = 200;
        pixel[3] = 255;
    }
    VideoFrame {
        data: Arc::from(data),
        width,
        height,
        format: PixelFormat::Bgra32,
        timestamp: MediaTimestamp::new(u64::from(index), 1, 30),
    }
}

async fn pump_client_ice(
    stream: &mut ClientStream,
    browser: &Arc<Mutex<WebRtcPeer>>,
    expected_to: &str,
    wait: Duration,
) {
    let deadline = Instant::now() + wait;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining.min(Duration::from_millis(20)), stream.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let value: Value = serde_json::from_str(text.as_str()).expect("client JSON");
                if value["type"] == "signal"
                    && value["to"] == expected_to
                    && value["data"]["kind"] == "ice-candidate"
                {
                    let candidate = ice_candidate_from_json(&value["data"]);
                    let result = browser.lock().await.add_ice_candidate(candidate).await;
                    assert!(result.is_ok(), "browser add candidate failed: {result:?}");
                }
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(error))) => panic!("client WS error: {error}"),
            Ok(None) => break,
            Err(_) => {}
        }
    }
}

async fn join_media_session(
    http: &mut FakeHttpServer,
    ws: &mut FakeWsServer,
    local_video: bool,
) -> (CallMediaSession, AcceptedWs) {
    join_media_session_with(http, ws, local_video, false).await
}

async fn join_media_session_with(
    http: &mut FakeHttpServer,
    ws: &mut FakeWsServer,
    local_video: bool,
    local_audio: bool,
) -> (CallMediaSession, AcceptedWs) {
    let mut config = test_call_config(&http.base_url, &ws.url, local_video);
    config.local_audio = local_audio;
    let session = CallMediaSession::spawn(config).expect("spawn media session");
    session.join(ROOM_ID, None).expect("send join command");

    let request = http.next_request().await;
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, format!("/api/rooms/{ROOM_ID}/join"));

    let connection = ws.next_connection().await;
    (session, connection)
}

fn test_audio_frame() -> AudioFrame {
    let mut data = Vec::with_capacity(960 * 2);
    for index in 0..960 {
        let sample = 0.4
            * (2.0 * std::f32::consts::PI * 440.0 * index as f32 / 48_000.0).sin();
        data.push(sample);
        data.push(sample);
    }
    AudioFrame::stereo_48k(data)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rust_offerer_sends_video_to_browser_answerer() {
    let mut http = FakeHttpServer::start(vec![FakeResponse::json(
        200,
        &fixture_text("join-response.json"),
    )]);
    let mut ws = FakeWsServer::start().await;
    let (session, mut connection) = join_media_session(&mut http, &mut ws, true).await;

    connection.send_json(fixture_json("room-state.json")).await;
    wait_call_snapshot(&session, |snapshot| {
        snapshot.room.connection == ConnectionState::Connected
    })
    .await;

    let (mut sink, mut stream) = connection.socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        while let Some(value) = out_rx.recv().await {
            if sink.send(Message::text(value.to_string())).await.is_err() {
                break;
            }
        }
    });

    let (browser_events_tx, mut browser_events_rx) = mpsc::unbounded_channel();
    let browser = WebRtcPeer::connect(WebRtcConfig::loopback(Vec::new()), browser_events_tx)
        .await
        .expect("browser peer");
    let browser = Arc::new(Mutex::new(browser));

    let ice_out = out_tx.clone();
    let browser_ice_task = tokio::spawn(async move {
        while let Some(event) = browser_events_rx.recv().await {
            if let WebRtcEvent::LocalIceCandidate(candidate) = event {
                let _ = ice_out.send(browser_ice_signal("user_789", &candidate));
            }
        }
    });

    // A new participant joins: the existing Rust member must send an offer.
    out_tx
        .send(json!({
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
        .expect("queue participant-joined");

    let mut pending_rust_ice = Vec::new();
    let offer_sdp = loop {
        let message = next_client_message(&mut stream).await;
        if message["type"] == "signal" && message["to"] == "user_789" {
            match message["data"]["kind"].as_str() {
                Some("offer") => {
                    break message["data"]["sdp"]
                        .as_str()
                        .expect("offer sdp")
                        .to_string();
                }
                Some("ice-candidate") => {
                    pending_rust_ice.push(ice_candidate_from_json(&message["data"]));
                }
                _ => {}
            }
        }
    };
    assert!(offer_sdp.contains("m=video"), "offer should include video");
    assert!(offer_sdp.contains("VP8"), "offer should include VP8");
    assert!(offer_sdp.contains("m=audio"), "offer should include audio");

    let answer_sdp = {
        let mut browser = browser.lock().await;
        browser
            .set_remote_offer(offer_sdp)
            .await
            .expect("browser remote offer");
        browser
            .add_video_track()
            .await
            .expect("browser video track");
        browser.create_answer().await.expect("browser answer")
    };
    out_tx
        .send(server_signal(
            "user_789",
            json!({ "kind": "answer", "sdp": answer_sdp }),
        ))
        .expect("queue answer");
    for candidate in pending_rust_ice {
        browser
            .lock()
            .await
            .add_ice_candidate(candidate)
            .await
            .expect("browser add pending candidate");
    }

    let mut frames = 0u32;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut delivered = false;
    while Instant::now() < deadline {
        let _ = session.push_video_frame(test_frame(frames));
        frames += 1;

        pump_client_ice(&mut stream, &browser, "user_789", Duration::from_millis(25)).await;

        let browser_packets = browser.lock().await.remote_packets_received();
        let snapshot = session.snapshot();
        let rust_bytes = snapshot
            .peers
            .get("user_789")
            .and_then(|peer| peer.stats.as_ref())
            .and_then(|stats| stats.outbound_video.as_ref())
            .map(|video| video.bytes_sent)
            .unwrap_or(0);
        if browser_packets > 0 && rust_bytes > 0 {
            delivered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        delivered,
        "browser did not receive Rust video in time: snapshot={:?}",
        session.snapshot()
    );

    // No relay-state should be reported for a loopback host pair.
    let snapshot = session.snapshot();
    assert!(!snapshot.relay);
    assert_eq!(
        snapshot
            .peers
            .get("user_789")
            .map(|peer| peer.connection_state),
        Some(gollum_call::PeerConnectionState::Connected)
    );

    browser_ice_task.abort();
    writer_task.abort();
    browser.lock().await.close().await;
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rust_answerer_replies_to_browser_offer_with_video() {
    let mut http = FakeHttpServer::start(vec![FakeResponse::json(
        200,
        &fixture_text("join-response.json"),
    )]);
    let mut ws = FakeWsServer::start().await;
    let (session, mut connection) = join_media_session(&mut http, &mut ws, true).await;

    connection.send_json(fixture_json("room-state.json")).await;
    wait_call_snapshot(&session, |snapshot| {
        snapshot.room.connection == ConnectionState::Connected
    })
    .await;

    let (mut sink, mut stream) = connection.socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        while let Some(value) = out_rx.recv().await {
            if sink.send(Message::text(value.to_string())).await.is_err() {
                break;
            }
        }
    });

    let (browser_events_tx, mut browser_events_rx) = mpsc::unbounded_channel();
    let browser = WebRtcPeer::connect(WebRtcConfig::loopback(Vec::new()), browser_events_tx)
        .await
        .expect("browser peer");
    let browser = Arc::new(Mutex::new(browser));

    let ice_out = out_tx.clone();
    let browser_ice_task = tokio::spawn(async move {
        while let Some(event) = browser_events_rx.recv().await {
            if let WebRtcEvent::LocalIceCandidate(candidate) = event {
                let _ = ice_out.send(browser_ice_signal("user_123", &candidate));
            }
        }
    });

    let offer_sdp = {
        let mut browser = browser.lock().await;
        browser
            .add_video_track()
            .await
            .expect("browser video track");
        browser.create_offer().await.expect("browser offer")
    };
    out_tx
        .send(server_signal(
            "user_123",
            json!({ "kind": "offer", "sdp": offer_sdp }),
        ))
        .expect("queue offer");

    // The existing browser member offers; Rust must respond with an answer.
    let mut got_answer = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !got_answer {
        assert!(Instant::now() < deadline, "timed out waiting for answer");
        match tokio::time::timeout(Duration::from_secs(2), stream.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let value: Value = serde_json::from_str(text.as_str()).expect("client JSON");
                if value["type"] == "signal" && value["to"] == "user_123" {
                    match value["data"]["kind"].as_str() {
                        Some("answer") => {
                            let sdp = value["data"]["sdp"]
                                .as_str()
                                .expect("answer sdp")
                                .to_string();
                            assert!(sdp.contains("m=video"), "answer should include video");
                            assert!(sdp.contains("VP8"), "answer should include VP8");
                            browser
                                .lock()
                                .await
                                .set_remote_answer(sdp)
                                .await
                                .expect("browser remote answer");
                            got_answer = true;
                        }
                        Some("ice-candidate") => {
                            let candidate = ice_candidate_from_json(&value["data"]);
                            browser
                                .lock()
                                .await
                                .add_ice_candidate(candidate)
                                .await
                                .expect("browser add candidate");
                        }
                        _ => {}
                    }
                }
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(error))) => panic!("client WS error: {error}"),
            Ok(None) => panic!("client WS stream ended"),
            Err(_) => {}
        }
    }

    let mut frames = 0u32;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut delivered = false;
    while Instant::now() < deadline {
        let _ = session.push_video_frame(test_frame(frames));
        frames += 1;

        pump_client_ice(&mut stream, &browser, "user_123", Duration::from_millis(25)).await;

        let browser_packets = browser.lock().await.remote_packets_received();
        let snapshot = session.snapshot();
        let rust_bytes = snapshot
            .peers
            .get("user_123")
            .and_then(|peer| peer.stats.as_ref())
            .and_then(|stats| stats.outbound_video.as_ref())
            .map(|video| video.bytes_sent)
            .unwrap_or(0);
        if browser_packets > 0 && rust_bytes > 0 {
            delivered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        delivered,
        "browser did not receive Rust video in time: snapshot={:?}",
        session.snapshot()
    );

    browser_ice_task.abort();
    writer_task.abort();
    browser.lock().await.close().await;
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enabling_camera_after_join_renegotiates_and_reports_media_state() {
    let mut http = FakeHttpServer::start(vec![FakeResponse::json(
        200,
        &fixture_text("join-response.json"),
    )]);
    let mut ws = FakeWsServer::start().await;
    let (session, mut connection) = join_media_session(&mut http, &mut ws, false).await;

    connection.send_json(fixture_json("room-state.json")).await;
    wait_call_snapshot(&session, |snapshot| {
        snapshot.room.connection == ConnectionState::Connected
    })
    .await;

    let (mut sink, mut stream) = connection.socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        while let Some(value) = out_rx.recv().await {
            if sink.send(Message::text(value.to_string())).await.is_err() {
                break;
            }
        }
    });

    let (browser_events_tx, mut browser_events_rx) = mpsc::unbounded_channel();
    let browser = WebRtcPeer::connect(WebRtcConfig::loopback(Vec::new()), browser_events_tx)
        .await
        .expect("browser peer");
    let browser = Arc::new(Mutex::new(browser));

    let ice_out = out_tx.clone();
    let browser_ice_task = tokio::spawn(async move {
        while let Some(event) = browser_events_rx.recv().await {
            if let WebRtcEvent::LocalIceCandidate(candidate) = event {
                let _ = ice_out.send(browser_ice_signal("user_123", &candidate));
            }
        }
    });

    // The joined browser publishes video first; Rust joins without a camera so
    // its answer carries no sending video track.
    let browser_offer = {
        let mut browser = browser.lock().await;
        browser
            .add_video_track()
            .await
            .expect("browser video track");
        browser.create_offer().await.expect("browser offer")
    };
    out_tx
        .send(server_signal(
            "user_123",
            json!({ "kind": "offer", "sdp": browser_offer }),
        ))
        .expect("queue browser offer");

    let mut pending_rust_ice = Vec::new();
    let answer_sdp = loop {
        let message = next_client_message(&mut stream).await;
        if message["type"] == "signal" && message["to"] == "user_123" {
            match message["data"]["kind"].as_str() {
                Some("answer") => {
                    break message["data"]["sdp"]
                        .as_str()
                        .expect("answer sdp")
                        .to_string();
                }
                Some("ice-candidate") => {
                    pending_rust_ice.push(ice_candidate_from_json(&message["data"]));
                }
                _ => {}
            }
        }
    };
    browser
        .lock()
        .await
        .set_remote_answer(answer_sdp)
        .await
        .expect("browser remote answer");
    for candidate in pending_rust_ice {
        browser
            .lock()
            .await
            .add_ice_candidate(candidate)
            .await
            .expect("browser add pending candidate");
    }

    wait_call_snapshot(&session, |snapshot| {
        snapshot.peers.get("user_123").is_some_and(|peer| {
            peer.remote_description_set && !peer.local_video
        })
    })
    .await;

    // Starting the camera after joining must report media-state and renegotiate
    // the existing connection to send video.
    session.set_local_video(true).expect("enable local video");

    let mut saw_camera_state = false;
    let mut pending_rust_ice = Vec::new();
    let renegotiation_offer = loop {
        let message = next_client_message(&mut stream).await;
        match message["type"].as_str() {
            Some("media-state") => {
                if message["camera"].as_bool() == Some(true) {
                    saw_camera_state = true;
                }
            }
            Some("signal") if message["to"] == "user_123" => {
                match message["data"]["kind"].as_str() {
                    Some("offer") => {
                        break message["data"]["sdp"]
                            .as_str()
                            .expect("offer sdp")
                            .to_string();
                    }
                    Some("ice-candidate") => {
                        pending_rust_ice.push(ice_candidate_from_json(&message["data"]));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    };
    assert!(saw_camera_state, "media-state should report camera=true");
    assert!(
        renegotiation_offer.contains("m=video"),
        "renegotiation offer should include video"
    );
    assert!(
        renegotiation_offer.contains("VP8"),
        "renegotiation offer should include VP8"
    );

    let renegotiation_answer = {
        let browser = browser.lock().await;
        browser
            .set_remote_offer(renegotiation_offer)
            .await
            .expect("browser remote renegotiation offer");
        browser.create_answer().await.expect("browser answer")
    };
    out_tx
        .send(server_signal(
            "user_123",
            json!({ "kind": "answer", "sdp": renegotiation_answer }),
        ))
        .expect("queue renegotiation answer");
    for candidate in pending_rust_ice {
        browser
            .lock()
            .await
            .add_ice_candidate(candidate)
            .await
            .expect("browser add pending candidate");
    }

    let mut frames = 0u32;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut delivered = false;
    while Instant::now() < deadline {
        let _ = session.push_video_frame(test_frame(frames));
        frames += 1;

        pump_client_ice(&mut stream, &browser, "user_123", Duration::from_millis(25)).await;

        let browser_packets = browser.lock().await.remote_packets_received();
        let snapshot = session.snapshot();
        let rust_bytes = snapshot
            .peers
            .get("user_123")
            .and_then(|peer| peer.stats.as_ref())
            .and_then(|stats| stats.outbound_video.as_ref())
            .map(|video| video.bytes_sent)
            .unwrap_or(0);
        if browser_packets > 0 && rust_bytes > 0 {
            delivered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        delivered,
        "browser did not receive Rust video after enabling camera: snapshot={:?}",
        session.snapshot()
    );

    browser_ice_task.abort();
    writer_task.abort();
    browser.lock().await.close().await;
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_video_is_decoded_and_cleared_when_participant_leaves() {
    let mut http = FakeHttpServer::start(vec![FakeResponse::json(
        200,
        &fixture_text("join-response.json"),
    )]);
    let mut ws = FakeWsServer::start().await;
    let (session, mut connection) = join_media_session(&mut http, &mut ws, false).await;
    let remote_videos = session.subscribe_remote_videos();

    connection.send_json(fixture_json("room-state.json")).await;
    wait_call_snapshot(&session, |snapshot| {
        snapshot.room.connection == ConnectionState::Connected
    })
    .await;

    let (mut sink, mut stream) = connection.socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        while let Some(value) = out_rx.recv().await {
            if sink.send(Message::text(value.to_string())).await.is_err() {
                break;
            }
        }
    });

    let (browser_events_tx, mut browser_events_rx) = mpsc::unbounded_channel();
    let browser = WebRtcPeer::connect(WebRtcConfig::loopback(Vec::new()), browser_events_tx)
        .await
        .expect("browser peer");
    let browser = Arc::new(Mutex::new(browser));

    let ice_out = out_tx.clone();
    let browser_ice_task = tokio::spawn(async move {
        while let Some(event) = browser_events_rx.recv().await {
            if let WebRtcEvent::LocalIceCandidate(candidate) = event {
                let _ = ice_out.send(browser_ice_signal("user_123", &candidate));
            }
        }
    });

    // The browser publishes video; Rust joined without a camera and answers
    // receive-only, then must receive and decode the remote VP8 stream.
    let browser_offer = {
        let mut browser = browser.lock().await;
        browser
            .add_video_track()
            .await
            .expect("browser video track");
        browser.create_offer().await.expect("browser offer")
    };
    out_tx
        .send(server_signal(
            "user_123",
            json!({ "kind": "offer", "sdp": browser_offer }),
        ))
        .expect("queue browser offer");

    let mut pending_rust_ice = Vec::new();
    let answer_sdp = loop {
        let message = next_client_message(&mut stream).await;
        if message["type"] == "signal" && message["to"] == "user_123" {
            match message["data"]["kind"].as_str() {
                Some("answer") => {
                    break message["data"]["sdp"]
                        .as_str()
                        .expect("answer sdp")
                        .to_string();
                }
                Some("ice-candidate") => {
                    pending_rust_ice.push(ice_candidate_from_json(&message["data"]));
                }
                _ => {}
            }
        }
    };
    browser
        .lock()
        .await
        .set_remote_answer(answer_sdp)
        .await
        .expect("browser remote answer");
    for candidate in pending_rust_ice {
        browser
            .lock()
            .await
            .add_ice_candidate(candidate)
            .await
            .expect("browser add pending candidate");
    }

    let mut encoder = Vp8Encoder::new(VideoEncodingConfig {
        codec: VideoCodec::Vp8,
        width: 64,
        height: 64,
        fps: 30,
        bitrate_bps: 300_000,
    })
    .expect("encoder");
    let mut frames = 0u32;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut received = None;
    while Instant::now() < deadline {
        let frame = test_frame(frames);
        frames += 1;
        if let Some(encoded) = encoder.encode(&frame).expect("encode") {
            let _ = browser
                .lock()
                .await
                .write_video_frame(&encoded, Duration::from_millis(33))
                .await;
        }
        pump_client_ice(&mut stream, &browser, "user_123", Duration::from_millis(25)).await;
        if let Some(frame) = remote_videos.borrow().get("user_123").cloned() {
            received = Some(frame);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let frame = received.unwrap_or_else(|| {
        panic!(
            "remote video frame was not decoded in time: snapshot={:?}",
            session.snapshot()
        )
    });
    assert_eq!((frame.width, frame.height), (64, 64));
    assert_eq!(frame.format, PixelFormat::Bgra32);
    assert_eq!(frame.data.len(), 64 * 64 * 4);

    out_tx
        .send(json!({
            "type": "participant-left",
            "userId": "user_123",
            "reason": "left"
        }))
        .expect("queue participant-left");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut cleared = false;
    while Instant::now() < deadline {
        if !remote_videos.borrow().contains_key("user_123") {
            cleared = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        cleared,
        "remote video should be cleared after participant-left: {:?}",
        remote_videos.borrow().keys().collect::<Vec<_>>()
    );

    browser_ice_task.abort();
    writer_task.abort();
    browser.lock().await.close().await;
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turn_credentials_failure_falls_back_to_default_stun() {
    let mut http = FakeHttpServer::start(vec![
        FakeResponse::json(500, r#"{"error":"boom"}"#),
        FakeResponse::json(200, &fixture_text("join-response.json")),
    ]);
    let mut ws = FakeWsServer::start().await;
    let mut config = CallMediaConfig::new(test_room_config(&http.base_url, &ws.url));
    config.local_udp_addrs = vec!["127.0.0.1:0".to_string()];
    config.stats_interval = Duration::from_millis(50);
    let session = CallMediaSession::spawn(config).expect("spawn media session");
    session.join(ROOM_ID, None).expect("send join command");

    let first = http.next_request().await;
    assert_eq!(first.method, "GET");
    assert_eq!(first.path, "/api/turn-credentials");
    let second = http.next_request().await;
    assert_eq!(second.method, "POST");
    assert_eq!(second.path, format!("/api/rooms/{ROOM_ID}/join"));

    let mut connection = ws.next_connection().await;
    connection.send_json(fixture_json("room-state.json")).await;
    let snapshot = wait_call_snapshot(&session, |snapshot| {
        snapshot.room.connection == ConnectionState::Connected
    })
    .await;
    assert_eq!(
        snapshot.notice.as_deref(),
        Some("TURN credentials are unavailable. Using default STUN servers.")
    );

    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rust_audio_is_sent_to_browser_answerer() {
    let mut http = FakeHttpServer::start(vec![FakeResponse::json(
        200,
        &fixture_text("join-response.json"),
    )]);
    let mut ws = FakeWsServer::start().await;
    let (session, mut connection) = join_media_session_with(&mut http, &mut ws, true, true).await;

    connection.send_json(fixture_json("room-state.json")).await;
    wait_call_snapshot(&session, |snapshot| {
        snapshot.room.connection == ConnectionState::Connected
    })
    .await;

    let (mut sink, mut stream) = connection.socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        while let Some(value) = out_rx.recv().await {
            if sink.send(Message::text(value.to_string())).await.is_err() {
                break;
            }
        }
    });

    let (browser_events_tx, mut browser_events_rx) = mpsc::unbounded_channel();
    let mut browser =
        WebRtcPeer::connect(WebRtcConfig::loopback(Vec::new()), browser_events_tx)
            .await
            .expect("browser peer");
    let mut browser_audio_rx = browser.take_remote_audio().expect("browser remote audio");
    let browser = Arc::new(Mutex::new(browser));

    let ice_out = out_tx.clone();
    let browser_ice_task = tokio::spawn(async move {
        while let Some(event) = browser_events_rx.recv().await {
            if let WebRtcEvent::LocalIceCandidate(candidate) = event {
                let _ = ice_out.send(browser_ice_signal("user_789", &candidate));
            }
        }
    });

    out_tx
        .send(json!({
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
        .expect("queue participant-joined");

    let mut pending_rust_ice = Vec::new();
    let offer_sdp = loop {
        let message = next_client_message(&mut stream).await;
        if message["type"] == "signal" && message["to"] == "user_789" {
            match message["data"]["kind"].as_str() {
                Some("offer") => {
                    break message["data"]["sdp"]
                        .as_str()
                        .expect("offer sdp")
                        .to_string();
                }
                Some("ice-candidate") => {
                    pending_rust_ice.push(ice_candidate_from_json(&message["data"]));
                }
                _ => {}
            }
        }
    };
    assert!(offer_sdp.contains("m=audio"), "offer should include audio");
    assert!(offer_sdp.contains("video"), "offer should include video");
    assert!(offer_sdp.contains("opus"), "offer should include Opus");

    let answer_sdp = {
        let browser = browser.lock().await;
        browser
            .set_remote_offer(offer_sdp)
            .await
            .expect("browser remote offer");
        browser.create_answer().await.expect("browser answer")
    };
    out_tx
        .send(server_signal(
            "user_789",
            json!({ "kind": "answer", "sdp": answer_sdp }),
        ))
        .expect("queue answer");
    for candidate in pending_rust_ice {
        browser
            .lock()
            .await
            .add_ice_candidate(candidate)
            .await
            .expect("browser add pending candidate");
    }

    let mut decoder = OpusAudioDecoder::new().expect("opus decoder");
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut delivered = false;
    while Instant::now() < deadline {
        let _ = session.push_audio_frame(test_audio_frame());
        pump_client_ice(&mut stream, &browser, "user_789", Duration::from_millis(25)).await;

        while let Ok(packet) = browser_audio_rx.try_recv() {
            if let Ok(frame) = decoder.decode(&packet.payload)
                && frame.rms() > 0.01
            {
                delivered = true;
            }
        }
        let snapshot = session.snapshot();
        let outbound_audio = snapshot
            .peers
            .get("user_789")
            .and_then(|peer| peer.stats.as_ref())
            .and_then(|stats| stats.outbound_audio.as_ref())
            .is_some_and(|audio| audio.bytes_sent > 0);
        if delivered && outbound_audio {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        delivered,
        "browser did not receive decoded Rust audio in time: snapshot={:?}",
        session.snapshot()
    );
    assert!(
        session
            .snapshot()
            .peers
            .get("user_789")
            .is_some_and(|peer| peer.local_audio),
        "peer snapshot should report local audio"
    );

    // Turning the camera off must not affect microphone transmission.
    while browser_audio_rx.try_recv().is_ok() {}
    session.set_local_video(false).expect("disable local video");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut delivered_without_camera = false;
    while Instant::now() < deadline {
        let _ = session.push_audio_frame(test_audio_frame());
        pump_client_ice(&mut stream, &browser, "user_789", Duration::from_millis(25)).await;
        while let Ok(packet) = browser_audio_rx.try_recv() {
            if let Ok(frame) = decoder.decode(&packet.payload)
                && frame.rms() > 0.01
            {
                delivered_without_camera = true;
            }
        }
        if delivered_without_camera {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        delivered_without_camera,
        "browser did not receive Rust audio after disabling the camera: snapshot={:?}",
        session.snapshot()
    );

    browser_ice_task.abort();
    writer_task.abort();
    browser.lock().await.close().await;
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_audio_is_decoded_to_remote_audio_stream() {
    let mut http = FakeHttpServer::start(vec![FakeResponse::json(
        200,
        &fixture_text("join-response.json"),
    )]);
    let mut ws = FakeWsServer::start().await;
    let (mut session, mut connection) =
        join_media_session_with(&mut http, &mut ws, false, false).await;
    let mut remote_audio = session.take_remote_audio().expect("remote audio receiver");

    connection.send_json(fixture_json("room-state.json")).await;
    wait_call_snapshot(&session, |snapshot| {
        snapshot.room.connection == ConnectionState::Connected
    })
    .await;

    let (mut sink, mut stream) = connection.socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        while let Some(value) = out_rx.recv().await {
            if sink.send(Message::text(value.to_string())).await.is_err() {
                break;
            }
        }
    });

    let (browser_events_tx, mut browser_events_rx) = mpsc::unbounded_channel();
    let browser = WebRtcPeer::connect(WebRtcConfig::loopback(Vec::new()), browser_events_tx)
        .await
        .expect("browser peer");
    let browser = Arc::new(Mutex::new(browser));

    let ice_out = out_tx.clone();
    let browser_ice_task = tokio::spawn(async move {
        while let Some(event) = browser_events_rx.recv().await {
            if let WebRtcEvent::LocalIceCandidate(candidate) = event {
                let _ = ice_out.send(browser_ice_signal("user_123", &candidate));
            }
        }
    });

    let browser_offer = {
        let mut browser = browser.lock().await;
        browser
            .add_audio_track()
            .await
            .expect("browser audio track");
        browser.create_offer().await.expect("browser offer")
    };
    out_tx
        .send(server_signal(
            "user_123",
            json!({ "kind": "offer", "sdp": browser_offer }),
        ))
        .expect("queue browser offer");

    let mut pending_rust_ice = Vec::new();
    let answer_sdp = loop {
        let message = next_client_message(&mut stream).await;
        if message["type"] == "signal" && message["to"] == "user_123" {
            match message["data"]["kind"].as_str() {
                Some("answer") => {
                    break message["data"]["sdp"]
                        .as_str()
                        .expect("answer sdp")
                        .to_string();
                }
                Some("ice-candidate") => {
                    pending_rust_ice.push(ice_candidate_from_json(&message["data"]));
                }
                _ => {}
            }
        }
    };
    browser
        .lock()
        .await
        .set_remote_answer(answer_sdp)
        .await
        .expect("browser remote answer");
    for candidate in pending_rust_ice {
        browser
            .lock()
            .await
            .add_ice_candidate(candidate)
            .await
            .expect("browser add pending candidate");
    }

    let mut encoder = OpusAudioEncoder::new(32_000).expect("opus encoder");
    let encoded = encoder
        .encode(&test_audio_frame())
        .expect("encode audio");
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut received = false;
    while Instant::now() < deadline {
        let _ = browser
            .lock()
            .await
            .write_audio_frame(&encoded)
            .await;
        pump_client_ice(&mut stream, &browser, "user_123", Duration::from_millis(25)).await;
        while let Ok(frame) = remote_audio.try_recv() {
            assert_eq!(frame.sample_rate, 48_000);
            assert_eq!(frame.channels, 2);
            assert_eq!(frame.data.len(), 960 * 2);
            if frame.rms() > 0.01 {
                received = true;
            }
        }
        if received {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        received,
        "remote audio was not decoded in time: snapshot={:?}",
        session.snapshot()
    );

    out_tx
        .send(json!({
            "type": "participant-left",
            "userId": "user_123",
            "reason": "left"
        }))
        .expect("queue participant-left");
    wait_call_snapshot(&session, |snapshot| !snapshot.peers.contains_key("user_123")).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    while remote_audio.try_recv().is_ok() {}
    let quiet = tokio::time::timeout(Duration::from_millis(300), remote_audio.recv())
        .await
        .is_err();
    assert!(
        quiet,
        "remote audio should stop after participant-left"
    );

    browser_ice_task.abort();
    writer_task.abort();
    browser.lock().await.close().await;
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enabling_audio_after_join_renegotiates_and_sends_audio() {
    let mut http = FakeHttpServer::start(vec![FakeResponse::json(
        200,
        &fixture_text("join-response.json"),
    )]);
    let mut ws = FakeWsServer::start().await;
    let (session, mut connection) = join_media_session_with(&mut http, &mut ws, false, false).await;

    connection.send_json(fixture_json("room-state.json")).await;
    wait_call_snapshot(&session, |snapshot| {
        snapshot.room.connection == ConnectionState::Connected
    })
    .await;

    let (mut sink, mut stream) = connection.socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        while let Some(value) = out_rx.recv().await {
            if sink.send(Message::text(value.to_string())).await.is_err() {
                break;
            }
        }
    });

    let (browser_events_tx, mut browser_events_rx) = mpsc::unbounded_channel();
    let mut browser = WebRtcPeer::connect(WebRtcConfig::loopback(Vec::new()), browser_events_tx)
        .await
        .expect("browser peer");
    let mut browser_audio_rx = browser.take_remote_audio().expect("browser remote audio");
    let browser = Arc::new(Mutex::new(browser));

    let ice_out = out_tx.clone();
    let browser_ice_task = tokio::spawn(async move {
        while let Some(event) = browser_events_rx.recv().await {
            if let WebRtcEvent::LocalIceCandidate(candidate) = event {
                let _ = ice_out.send(browser_ice_signal("user_123", &candidate));
            }
        }
    });

    // The browser already has a microphone and offers first; Rust joins and
    // answers without local audio.
    let browser_offer = {
        let mut browser = browser.lock().await;
        browser
            .add_audio_track()
            .await
            .expect("browser audio track");
        browser.create_offer().await.expect("browser offer")
    };
    out_tx
        .send(server_signal(
            "user_123",
            json!({ "kind": "offer", "sdp": browser_offer }),
        ))
        .expect("queue browser offer");

    let mut pending_rust_ice = Vec::new();
    let answer_sdp = loop {
        let message = next_client_message(&mut stream).await;
        if message["type"] == "signal" && message["to"] == "user_123" {
            match message["data"]["kind"].as_str() {
                Some("answer") => {
                    break message["data"]["sdp"]
                        .as_str()
                        .expect("answer sdp")
                        .to_string();
                }
                Some("ice-candidate") => {
                    pending_rust_ice.push(ice_candidate_from_json(&message["data"]));
                }
                _ => {}
            }
        }
    };
    browser
        .lock()
        .await
        .set_remote_answer(answer_sdp)
        .await
        .expect("browser remote answer");
    for candidate in pending_rust_ice {
        browser
            .lock()
            .await
            .add_ice_candidate(candidate)
            .await
            .expect("browser add pending candidate");
    }

    wait_call_snapshot(&session, |snapshot| {
        snapshot
            .peers
            .get("user_123")
            .is_some_and(|peer| peer.remote_description_set && !peer.local_audio)
    })
    .await;

    // Starting the microphone after joining must report media-state and
    // renegotiate the connection to send audio.
    session.set_local_audio(true).expect("enable local audio");

    let mut saw_microphone_state = false;
    let mut pending_rust_ice = Vec::new();
    let renegotiation_offer = loop {
        let message = next_client_message(&mut stream).await;
        match message["type"].as_str() {
            Some("media-state") => {
                if message["microphone"].as_bool() == Some(true) {
                    saw_microphone_state = true;
                }
            }
            Some("signal") if message["to"] == "user_123" => {
                match message["data"]["kind"].as_str() {
                    Some("offer") => {
                        break message["data"]["sdp"]
                            .as_str()
                            .expect("offer sdp")
                            .to_string();
                    }
                    Some("ice-candidate") => {
                        pending_rust_ice.push(ice_candidate_from_json(&message["data"]));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    };
    assert!(
        saw_microphone_state,
        "media-state should report microphone=true"
    );
    assert!(
        renegotiation_offer.contains("m=audio"),
        "renegotiation offer should include audio"
    );
    assert!(
        renegotiation_offer.contains("opus"),
        "renegotiation offer should include Opus"
    );

    let renegotiation_answer = {
        let browser = browser.lock().await;
        browser
            .set_remote_offer(renegotiation_offer)
            .await
            .expect("browser remote renegotiation offer");
        browser.create_answer().await.expect("browser answer")
    };
    out_tx
        .send(server_signal(
            "user_123",
            json!({ "kind": "answer", "sdp": renegotiation_answer }),
        ))
        .expect("queue renegotiation answer");
    for candidate in pending_rust_ice {
        browser
            .lock()
            .await
            .add_ice_candidate(candidate)
            .await
            .expect("browser add pending candidate");
    }

    let mut decoder = OpusAudioDecoder::new().expect("opus decoder");
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut delivered = false;
    while Instant::now() < deadline {
        let _ = session.push_audio_frame(test_audio_frame());
        pump_client_ice(&mut stream, &browser, "user_123", Duration::from_millis(25)).await;
        while let Ok(packet) = browser_audio_rx.try_recv() {
            if let Ok(frame) = decoder.decode(&packet.payload)
                && frame.rms() > 0.01
            {
                delivered = true;
            }
        }
        let snapshot = session.snapshot();
        let outbound_audio = snapshot
            .peers
            .get("user_123")
            .and_then(|peer| peer.stats.as_ref())
            .and_then(|stats| stats.outbound_audio.as_ref())
            .is_some_and(|audio| audio.bytes_sent > 0);
        if delivered && outbound_audio {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        delivered,
        "browser did not receive decoded Rust audio after enabling the microphone: snapshot={:?}",
        session.snapshot()
    );

    browser_ice_task.abort();
    writer_task.abort();
    browser.lock().await.close().await;
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn media_session_sends_and_receives_chat() {
    let mut http = FakeHttpServer::start(vec![FakeResponse::json(
        200,
        &fixture_text("join-response.json"),
    )]);
    let mut ws = FakeWsServer::start().await;
    let (session, mut connection) = join_media_session(&mut http, &mut ws, false).await;

    connection.send_json(fixture_json("room-state.json")).await;
    wait_call_snapshot(&session, |snapshot| {
        snapshot.room.connection == ConnectionState::Connected
    })
    .await;

    assert!(
        matches!(session.send_chat("   "), Err(RoomError::InvalidInput(_))),
        "blank chat messages must be rejected"
    );
    assert!(
        matches!(
            session.send_chat("x".repeat(2001)),
            Err(RoomError::InvalidInput(_))
        ),
        "oversized chat messages must be rejected"
    );

    let (mut sink, mut stream) = connection.socket.split();
    session.send_chat("  hello  ").expect("send chat");

    let sent = loop {
        let message = next_client_message(&mut stream).await;
        if message["type"] == "chat" {
            break message;
        }
    };
    assert_eq!(sent, json!({ "type": "chat", "text": "hello" }));

    sink.send(Message::text(fixture_text("chat-server.json")))
        .await
        .expect("send server chat");

    let snapshot = wait_call_snapshot(&session, |snapshot| snapshot.room.chat.len() == 1).await;
    assert_eq!(snapshot.room.chat[0].from_email, "alice@example.com");
    assert_eq!(snapshot.room.chat[0].text, "大家好");

    session.shutdown().await;
}
