use super::model::{Location, LocationError, LocationSource};
use super::provider::{LocationProvider, LocationRequest};

/// Reserved system location provider.
///
/// Future implementations:
/// - macOS: `CLLocationManager` (CoreLocation)
/// - Windows: `Windows.Devices.Geolocation.Geolocator` (WinRT)
///
/// System permissions and platform APIs are intentionally not wired up yet;
/// the provider reports `Unsupported` so the rest of the location module can
/// already depend on the shared interface.
pub struct SystemLocationProvider;

impl SystemLocationProvider {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SystemLocationProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl LocationProvider for SystemLocationProvider {
    fn source(&self) -> LocationSource {
        LocationSource::System
    }

    fn fetch(&self, _request: &LocationRequest) -> Result<Location, LocationError> {
        Err(LocationError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_provider_is_reserved_and_unsupported() {
        let provider = SystemLocationProvider::new();
        assert_eq!(provider.source(), LocationSource::System);
        assert_eq!(provider.fetch(&LocationRequest::default()), Err(LocationError::Unsupported));
    }
}
