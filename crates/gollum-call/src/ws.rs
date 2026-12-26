use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Error as WebSocketError;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use crate::error::RoomError;
use crate::http::RoomHttpClient;

pub type RoomWebSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub(crate) async fn connect_room_websocket(
    client: &RoomHttpClient,
    room_id: &str,
) -> Result<RoomWebSocket, RoomError> {
    let url = client.websocket_url(room_id)?;
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|error| RoomError::InvalidUrl(error.to_string()))?;

    if let Some(cookie) = client.cookie_header_for(&url) {
        let value = HeaderValue::from_str(&cookie)
            .map_err(|error| RoomError::Protocol(format!("invalid cookie header: {error}")))?;
        request.headers_mut().insert("cookie", value);
    }

    match connect_async(request).await {
        Ok((stream, _response)) => Ok(stream),
        Err(error) => Err(map_connect_error(error)),
    }
}

fn map_connect_error(error: WebSocketError) -> RoomError {
    match error {
        WebSocketError::Http(response) => {
            let status = response.status().as_u16();
            match status {
                401 => RoomError::Unauthorized,
                403 => RoomError::Forbidden("WebSocket handshake rejected".to_string()),
                404 => RoomError::RoomNotFound,
                409 => RoomError::RoomClosed,
                _ => RoomError::WebSocket(format!("handshake failed with status {status}")),
            }
        }
        other => RoomError::WebSocket(other.to_string()),
    }
}
