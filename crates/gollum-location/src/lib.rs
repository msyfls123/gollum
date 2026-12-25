//! Shared location service, cache, and location providers.

pub mod cache;
pub mod ipinfo;
pub mod model;
pub mod provider;
pub mod service;
pub mod system;

pub use cache::{
    LOCATION_CACHE_FILE_NAME, LOCATION_CACHE_TTL_SECS, LOCATION_CACHE_VERSION, LocationCache,
    location_cache_path,
};
pub use ipinfo::{IPINFO_ENDPOINT, IpInfoProvider};
pub use model::{
    Location, LocationError, LocationSnapshot, LocationSource, ManualLocationInput,
};
pub use provider::{LocationProvider, LocationRequest};
pub use service::LocationService;
pub use system::SystemLocationProvider;
