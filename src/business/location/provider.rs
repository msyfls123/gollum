use super::model::{Location, LocationError, LocationSource};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocationRequest {
    /// Ignore a still-fresh cached automatic location and ask the provider.
    pub force_refresh: bool,
}

impl LocationRequest {
    pub fn cached() -> Self {
        Self {
            force_refresh: false,
        }
    }

    pub fn force_refresh() -> Self {
        Self {
            force_refresh: true,
        }
    }
}

/// A source of location data. Implementations run off the UI thread.
pub trait LocationProvider: Send + Sync {
    fn source(&self) -> LocationSource;
    fn fetch(&self, request: &LocationRequest) -> Result<Location, LocationError>;
}
