use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Where a stored location came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LocationSource {
    IpInfo,
    System,
    Manual,
}

impl LocationSource {
    /// Short English label shown in the location UI.
    pub fn label(self) -> &'static str {
        match self {
            Self::IpInfo => "IP",
            Self::System => "System",
            Self::Manual => "Manual",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Location {
    pub latitude: f64,
    pub longitude: f64,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub city: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub postal_code: Option<String>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub org: Option<String>,
    #[serde(default)]
    pub ip: Option<String>,
    #[serde(default)]
    pub accuracy_m: Option<f64>,
    pub source: LocationSource,
    pub updated_at: i64,
}

impl Location {
    pub fn is_valid_coordinates(latitude: f64, longitude: f64) -> bool {
        latitude.is_finite()
            && longitude.is_finite()
            && (-90.0..=90.0).contains(&latitude)
            && (-180.0..=180.0).contains(&longitude)
    }

    pub fn validate_coordinates(latitude: f64, longitude: f64) -> Result<(), LocationError> {
        if !latitude.is_finite() || !(-90.0..=90.0).contains(&latitude) {
            return Err(LocationError::InvalidLatitude);
        }
        if !longitude.is_finite() || !(-180.0..=180.0).contains(&longitude) {
            return Err(LocationError::InvalidLongitude);
        }
        Ok(())
    }

    pub fn is_valid(&self) -> bool {
        Self::is_valid_coordinates(self.latitude, self.longitude)
    }

    pub fn display_name(&self) -> String {
        if let Some(label) = self.label.as_deref().map(str::trim).filter(|label| !label.is_empty()) {
            return label.to_string();
        }

        let parts: Vec<&str> = [self.city.as_deref(), self.region.as_deref(), self.country.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if !parts.is_empty() {
            return parts.join(", ");
        }

        self.coordinates_label()
    }

    pub fn coordinates_label(&self) -> String {
        format!("{:.4}, {:.4}", self.latitude, self.longitude)
    }
}

/// A user-entered manual location.
#[derive(Clone, Debug, PartialEq)]
pub struct ManualLocationInput {
    pub latitude: f64,
    pub longitude: f64,
    pub label: Option<String>,
}

impl ManualLocationInput {
    pub fn new(
        latitude: f64,
        longitude: f64,
        label: Option<String>,
    ) -> Result<Self, LocationError> {
        Location::validate_coordinates(latitude, longitude)?;
        Ok(Self {
            latitude,
            longitude,
            label: label
                .map(|label| label.trim().to_string())
                .filter(|label| !label.is_empty()),
        })
    }

    /// Parses form text into a validated manual location.
    pub fn parse(latitude: &str, longitude: &str, label: &str) -> Result<Self, LocationError> {
        let latitude = latitude
            .trim()
            .parse::<f64>()
            .map_err(|_| LocationError::InvalidLatitude)?;
        let longitude = longitude
            .trim()
            .parse::<f64>()
            .map_err(|_| LocationError::InvalidLongitude)?;
        Self::new(latitude, longitude, Some(label.to_string()))
    }
}

/// Read-only snapshot rendered by `LocationView`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocationSnapshot {
    pub current: Option<Location>,
    pub auto: Option<Location>,
    pub manual: bool,
    pub pending: bool,
    pub last_request_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum LocationError {
    #[error("Latitude must be a valid number between -90 and 90.")]
    InvalidLatitude,
    #[error("Longitude must be a valid number between -180 and 180.")]
    InvalidLongitude,
    #[error("Unable to reach the location service.")]
    Network(String),
    #[error("The location request timed out.")]
    Timeout,
    #[error("The location service returned HTTP {0}.")]
    HttpStatus(u16),
    #[error("The location service returned an invalid response.")]
    InvalidResponse(String),
    #[error("System location is not available on this platform.")]
    Unsupported,
    #[error("Location permission was denied.")]
    PermissionDenied,
    #[error("The location request was cancelled.")]
    Cancelled,
    #[error("Unable to save the location cache.")]
    Storage(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_manual_coordinates() {
        assert!(Location::validate_coordinates(90.0, 180.0).is_ok());
        assert!(Location::validate_coordinates(-90.0, -180.0).is_ok());
        assert_eq!(
            Location::validate_coordinates(90.1, 0.0),
            Err(LocationError::InvalidLatitude)
        );
        assert_eq!(
            Location::validate_coordinates(0.0, -180.1),
            Err(LocationError::InvalidLongitude)
        );
        assert!(Location::validate_coordinates(f64::NAN, 0.0).is_err());
        assert!(Location::validate_coordinates(0.0, f64::INFINITY).is_err());
    }

    #[test]
    fn parses_manual_location_form() {
        let input = ManualLocationInput::parse(" 31.2304 ", " 121.4737 ", " Shanghai ").unwrap();
        assert_eq!(input.latitude, 31.2304);
        assert_eq!(input.longitude, 121.4737);
        assert_eq!(input.label.as_deref(), Some("Shanghai"));

        assert_eq!(
            ManualLocationInput::parse("nope", "121.4737", ""),
            Err(LocationError::InvalidLatitude)
        );
        assert_eq!(
            ManualLocationInput::parse("31.2304", "nope", ""),
            Err(LocationError::InvalidLongitude)
        );
        assert_eq!(
            ManualLocationInput::parse("95", "121.4737", ""),
            Err(LocationError::InvalidLatitude)
        );
        assert_eq!(ManualLocationInput::parse("31.2304", "121.4737", "  ").unwrap().label, None);
    }

    #[test]
    fn formats_display_name_with_label_then_place_then_coordinates() {
        let mut location = Location {
            latitude: 37.7749,
            longitude: -122.4194,
            label: None,
            city: Some("San Francisco".into()),
            region: Some("California".into()),
            country: Some("US".into()),
            postal_code: None,
            timezone: None,
            org: None,
            ip: None,
            accuracy_m: None,
            source: LocationSource::IpInfo,
            updated_at: 0,
        };
        assert_eq!(location.display_name(), "San Francisco, California, US");

        location.label = Some("Office".into());
        assert_eq!(location.display_name(), "Office");

        location.label = None;
        location.city = None;
        location.region = None;
        location.country = None;
        assert_eq!(location.display_name(), "37.7749, -122.4194");
    }
}
