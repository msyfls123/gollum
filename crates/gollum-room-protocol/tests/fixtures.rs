use std::fs;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use gollum_room_protocol::{
    ClientMessage, CreateRoomRequest, CreateRoomResponse, JoinError, JoinRequest, JoinResponse,
    RoomListResponse, ProtocolError, ServerMessage, TurnCredentials,
};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("protocol")
        .join("room")
        .join("v1")
        .join("fixtures")
}

fn fixture_value(name: &str) -> Value {
    let path = fixtures_dir().join(name);
    let contents = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
    serde_json::from_str(&contents)
        .unwrap_or_else(|error| panic!("invalid JSON in {}: {error}", path.display()))
}

fn assert_roundtrip<T>(name: &str)
where
    T: DeserializeOwned + Serialize,
{
    let value = fixture_value(name);
    let parsed: T = serde_json::from_value(value.clone())
        .unwrap_or_else(|error| panic!("failed to parse {name}: {error}"));
    let serialized = serde_json::to_value(&parsed)
        .unwrap_or_else(|error| panic!("failed to serialize {name}: {error}"));
    assert_eq!(serialized, value, "{name} roundtrip mismatch");
}

fn assert_server_roundtrip(name: &str) {
    let value = fixture_value(name);
    let parsed = ServerMessage::parse_value(value.clone())
        .unwrap_or_else(|error| panic!("failed to parse {name}: {error}"))
        .unwrap_or_else(|| panic!("{name} was treated as an unknown server message"));
    let serialized = serde_json::to_value(&parsed)
        .unwrap_or_else(|error| panic!("failed to serialize {name}: {error}"));
    assert_eq!(serialized, value, "{name} roundtrip mismatch");
}

fn assert_client_roundtrip(name: &str) {
    let value = fixture_value(name);
    let parsed: ClientMessage = serde_json::from_value(value.clone())
        .unwrap_or_else(|error| panic!("failed to parse {name}: {error}"));
    let serialized = serde_json::to_value(&parsed)
        .unwrap_or_else(|error| panic!("failed to serialize {name}: {error}"));
    assert_eq!(serialized, value, "{name} roundtrip mismatch");
}

#[test]
fn client_message_fixtures_roundtrip() {
    for name in [
        "chat-client.json",
        "close-room-client.json",
        "leave-client.json",
        "media-state-client.json",
        "ping-client.json",
        "relay-state-client.json",
        "set-admin-client.json",
        "signal-answer-client.json",
        "signal-ice-client.json",
        "signal-offer-client.json",
    ] {
        assert_client_roundtrip(name);
    }
}

#[test]
fn server_message_fixtures_roundtrip() {
    for name in [
        "admin-changed.json",
        "chat-server.json",
        "error.json",
        "media-state-server.json",
        "participant-joined.json",
        "participant-left.json",
        "pong.json",
        "quality-policy.json",
        "room-closed.json",
        "room-state.json",
        "signal-server.json",
    ] {
        assert_server_roundtrip(name);
    }
}

#[test]
fn http_fixtures_roundtrip() {
    assert_roundtrip::<CreateRoomRequest>("create-room-request.json");
    assert_roundtrip::<CreateRoomResponse>("create-room-response.json");
    assert_roundtrip::<JoinError>("join-error.json");
    assert_roundtrip::<JoinRequest>("join-request.json");
    assert_roundtrip::<JoinResponse>("join-response.json");
    assert_roundtrip::<RoomListResponse>("room-list-response.json");
    assert_roundtrip::<TurnCredentials>("turn-credentials.json");
}

#[test]
fn all_vendored_fixtures_are_covered() {
    let mut fixtures: Vec<String> = fs::read_dir(fixtures_dir())
        .expect("read fixtures dir")
        .map(|entry| entry.expect("fixture entry").file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".json"))
        .collect();
    fixtures.sort();

    let expected = [
        "admin-changed.json",
        "chat-client.json",
        "chat-server.json",
        "close-room-client.json",
        "create-room-request.json",
        "create-room-response.json",
        "error.json",
        "join-error.json",
        "join-request.json",
        "join-response.json",
        "leave-client.json",
        "media-state-client.json",
        "media-state-server.json",
        "participant-joined.json",
        "participant-left.json",
        "ping-client.json",
        "pong.json",
        "quality-policy.json",
        "relay-state-client.json",
        "room-closed.json",
        "room-list-response.json",
        "room-state.json",
        "set-admin-client.json",
        "signal-answer-client.json",
        "signal-ice-client.json",
        "signal-offer-client.json",
        "signal-server.json",
        "turn-credentials.json",
    ];
    assert_eq!(fixtures, expected);
}

#[test]
fn unknown_server_messages_are_ignored() {
    let value = serde_json::json!({
        "type": "future-message",
        "payload": { "anything": true }
    });
    assert_eq!(ServerMessage::parse_value(value).unwrap(), None);
}

#[test]
fn unknown_fields_on_known_messages_are_ignored() {
    let value = fixture_value("room-state.json");
    let mut object = value.as_object().cloned().expect("object fixture");
    object.insert("protocolVersion".to_string(), Value::from(1));
    let parsed = ServerMessage::parse_value(Value::Object(object))
        .expect("parse")
        .expect("known message");
    assert!(matches!(parsed, ServerMessage::RoomState { .. }));
}

#[test]
fn missing_type_and_malformed_known_messages_fail() {
    let missing_type = serde_json::json!({ "room": {} });
    assert!(matches!(
        ServerMessage::parse_value(missing_type),
        Err(ProtocolError::MissingType)
    ));

    let malformed = serde_json::json!({
        "type": "room-state",
        "room": "not-an-object"
    });
    assert!(matches!(
        ServerMessage::parse_value(malformed),
        Err(ProtocolError::Json(_))
    ));
}

#[test]
fn optional_fields_are_accepted_when_absent() {
    let value = serde_json::json!({
        "type": "participant-left",
        "userId": "user_456",
        "reason": "left"
    });
    let parsed = ServerMessage::parse_value(value)
        .expect("parse")
        .expect("known message");
    match parsed {
        ServerMessage::ParticipantLeft {
            new_admin_user_id,
            ..
        } => assert!(new_admin_user_id.is_none()),
        other => panic!("unexpected message: {other:?}"),
    }

    let value = serde_json::json!({
        "type": "signal",
        "from": "user_456",
        "data": {
            "kind": "ice-candidate",
            "candidate": { "candidate": "candidate:1 1 udp 1 127.0.0.1 1 typ host" }
        }
    });
    let parsed = ServerMessage::parse_str(&value.to_string())
        .expect("parse")
        .expect("known message");
    assert!(matches!(parsed, ServerMessage::Signal { .. }));
}
