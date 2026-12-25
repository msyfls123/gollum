use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, USER_AGENT};
use serde::Deserialize;

use super::model::{Location, LocationError, LocationSource};
use super::provider::{LocationProvider, LocationRequest};

pub const IPINFO_ENDPOINT: &str = "https://ipinfo.io/json";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub struct IpInfoProvider {
    endpoint: String,
    client: Result<Client, String>,
}

impl IpInfoProvider {
    pub fn new() -> Self {
        Self::with_endpoint(IPINFO_ENDPOINT)
    }

    pub fn with_endpoint(endpoint: impl Into<String>) -> Self {
        let client = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|error| error.to_string());
        Self {
            endpoint: endpoint.into(),
            client,
        }
    }

    fn client(&self) -> Result<&Client, LocationError> {
        self.client
            .as_ref()
            .map_err(|error| LocationError::Network(error.clone()))
    }
}

impl Default for IpInfoProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl LocationProvider for IpInfoProvider {
    fn source(&self) -> LocationSource {
        LocationSource::IpInfo
    }

    fn fetch(&self, _request: &LocationRequest) -> Result<Location, LocationError> {
        let response = self
            .client()?
            .get(&self.endpoint)
            .header(ACCEPT, "application/json")
            .header(USER_AGENT, concat!("gollum/", env!("CARGO_PKG_VERSION")))
            .send()
            .map_err(map_reqwest_error)?;
        let status = response.status();
        if !status.is_success() {
            return Err(LocationError::HttpStatus(status.as_u16()));
        }
        let body = response.text().map_err(map_reqwest_error)?;
        parse_ipinfo_response(&body, now_unix_secs())
    }
}

fn map_reqwest_error(error: reqwest::Error) -> LocationError {
    if error.is_timeout() {
        LocationError::Timeout
    } else {
        LocationError::Network(error.to_string())
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Deserialize)]
struct IpInfoResponse {
    ip: Option<String>,
    city: Option<String>,
    region: Option<String>,
    country: Option<String>,
    loc: Option<String>,
    org: Option<String>,
    postal: Option<String>,
    timezone: Option<String>,
}

/// Parses the `https://ipinfo.io/json` payload into a normalized [`Location`].
pub fn parse_ipinfo_response(body: &str, updated_at: i64) -> Result<Location, LocationError> {
    let response: IpInfoResponse = serde_json::from_str(body)
        .map_err(|error| LocationError::InvalidResponse(error.to_string()))?;
    let loc = response
        .loc
        .as_deref()
        .map(str::trim)
        .filter(|loc| !loc.is_empty())
        .ok_or_else(|| LocationError::InvalidResponse("missing loc field".to_string()))?;
    let (latitude_text, longitude_text) = loc
        .split_once(',')
        .ok_or_else(|| LocationError::InvalidResponse("malformed loc field".to_string()))?;
    let latitude = latitude_text
        .trim()
        .parse::<f64>()
        .map_err(|_| LocationError::InvalidResponse("invalid latitude".to_string()))?;
    let longitude = longitude_text
        .trim()
        .parse::<f64>()
        .map_err(|_| LocationError::InvalidResponse("invalid longitude".to_string()))?;
    if Location::validate_coordinates(latitude, longitude).is_err() {
        return Err(LocationError::InvalidResponse(
            "coordinates out of range".to_string(),
        ));
    }

    Ok(Location {
        latitude,
        longitude,
        label: None,
        city: clean(response.city),
        region: clean(response.region),
        country: clean(response.country),
        postal_code: clean(response.postal),
        timezone: clean(response.timezone),
        org: clean(response.org),
        ip: clean(response.ip),
        accuracy_m: None,
        source: LocationSource::IpInfo,
        updated_at,
    })
}

fn clean(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_ipinfo_response() {
        let body = r#"{
            "ip": "203.0.113.10",
            "city": "San Francisco",
            "region": "California",
            "country": "US",
            "loc": "37.7749,-122.4194",
            "org": "Example Org",
            "postal": "94107",
            "timezone": "America/Los_Angeles"
        }"#;
        let location = parse_ipinfo_response(body, 1_700_000_000).unwrap();
        assert_eq!(location.latitude, 37.7749);
        assert_eq!(location.longitude, -122.4194);
        assert_eq!(location.city.as_deref(), Some("San Francisco"));
        assert_eq!(location.region.as_deref(), Some("California"));
        assert_eq!(location.country.as_deref(), Some("US"));
        assert_eq!(location.postal_code.as_deref(), Some("94107"));
        assert_eq!(location.timezone.as_deref(), Some("America/Los_Angeles"));
        assert_eq!(location.org.as_deref(), Some("Example Org"));
        assert_eq!(location.ip.as_deref(), Some("203.0.113.10"));
        assert_eq!(location.source, LocationSource::IpInfo);
        assert_eq!(location.updated_at, 1_700_000_000);
        assert!(location.accuracy_m.is_none());
    }

    #[test]
    fn parses_optional_fields_missing() {
        let location = parse_ipinfo_response(r#"{"loc":"0,0"}"#, 42).unwrap();
        assert_eq!(location.latitude, 0.0);
        assert_eq!(location.longitude, 0.0);
        assert!(location.city.is_none());
        assert!(location.country.is_none());
    }

    #[test]
    fn rejects_missing_or_invalid_ipinfo_payloads() {
        assert!(matches!(
            parse_ipinfo_response(r#"{"city":"Nowhere"}"#, 0),
            Err(LocationError::InvalidResponse(_))
        ));
        assert!(matches!(
            parse_ipinfo_response(r#"{"loc":"not-a-location"}"#, 0),
            Err(LocationError::InvalidResponse(_))
        ));
        assert!(matches!(
            parse_ipinfo_response(r#"{"loc":"91,0"}"#, 0),
            Err(LocationError::InvalidResponse(_))
        ));
        assert!(matches!(
            parse_ipinfo_response("not json", 0),
            Err(LocationError::InvalidResponse(_))
        ));
    }
}
