use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use gollum::location::{
    IPINFO_ENDPOINT, IpInfoProvider, LocationError, LocationProvider, LocationRequest,
    LocationSource,
};

#[derive(Debug)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

struct FakeServer {
    base_url: String,
    requests: Receiver<RecordedRequest>,
    thread: thread::JoinHandle<()>,
}

impl FakeServer {
    fn start(status: u16, body: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake server");
        let address = listener.local_addr().expect("local address");
        let (sender, requests) = mpsc::channel();
        let thread = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept request");
            let request = read_request(&mut stream);
            let _ = sender.send(request);
            let _ = write_response(&mut stream, status, body);
        });
        Self {
            base_url: format!("http://{address}"),
            requests,
            thread,
        }
    }

    fn next_request(&self) -> RecordedRequest {
        self.requests
            .recv_timeout(Duration::from_secs(5))
            .expect("expected a request")
    }

    fn join(self) {
        self.thread.join().expect("fake server thread");
    }
}

fn read_request(stream: &mut TcpStream) -> RecordedRequest {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        let read = stream.read(&mut chunk).expect("read request");
        assert!(read > 0, "connection closed before headers");
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
    };

    let head = String::from_utf8_lossy(&buffer[..header_end]);
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts.next().unwrap_or_default().to_string();
    let path = request_parts.next().unwrap_or_default().to_string();
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .collect();

    RecordedRequest {
        method,
        path,
        headers,
    }
}

fn write_response(stream: &mut TcpStream, status: u16, body: &str) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

#[test]
fn ipinfo_endpoint_is_production_json_url() {
    assert_eq!(IPINFO_ENDPOINT, "https://ipinfo.io/json");
}

#[test]
fn ipinfo_provider_requests_json_without_auth_cookie() {
    let body = r#"{
        "ip": "203.0.113.10",
        "city": "San Francisco",
        "region": "California",
        "country": "US",
        "loc": "37.7749,-122.4194",
        "timezone": "America/Los_Angeles"
    }"#;
    let server = FakeServer::start(200, body);
    let provider = IpInfoProvider::with_endpoint(format!("{}/json", server.base_url));
    let location = provider
        .fetch(&LocationRequest::force_refresh())
        .expect("fetch location");

    let request = server.next_request();
    server.join();

    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/json");
    assert_eq!(request.header("Accept"), Some("application/json"));
    assert!(request
        .header("User-Agent")
        .is_some_and(|value| value.starts_with("gollum/")));
    assert!(request.header("Cookie").is_none());
    assert!(request.header("Origin").is_none());

    assert_eq!(location.source, LocationSource::IpInfo);
    assert_eq!(location.latitude, 37.7749);
    assert_eq!(location.longitude, -122.4194);
    assert_eq!(location.city.as_deref(), Some("San Francisco"));
    assert_eq!(location.country.as_deref(), Some("US"));
}

#[test]
fn ipinfo_provider_maps_http_errors() {
    let server = FakeServer::start(429, r#"{"error":"rate limited"}"#);
    let provider = IpInfoProvider::with_endpoint(format!("{}/json", server.base_url));
    let error = provider
        .fetch(&LocationRequest::force_refresh())
        .expect_err("expected HTTP error");
    let request = server.next_request();
    server.join();

    assert_eq!(request.path, "/json");
    assert_eq!(error, LocationError::HttpStatus(429));
}
