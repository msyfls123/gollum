//! GPUI binding for the shared location service.

use std::path::PathBuf;

use gpui::{AppContext as _, Context};
use gollum_location::LocationService as CoreLocationService;

pub use gollum_location::{
    IPINFO_ENDPOINT, LOCATION_CACHE_FILE_NAME, LOCATION_CACHE_TTL_SECS, LOCATION_CACHE_VERSION,
    IpInfoProvider, Location, LocationCache, LocationError, LocationProvider, LocationRequest,
    LocationSnapshot, LocationSource, ManualLocationInput, SystemLocationProvider,
    location_cache_path,
};

/// Application-wide shared location service.
///
/// Stored as a GPUI entity in `AppController` so all windows observe the same
/// cache and update when a request completes or the manual override changes.
pub struct LocationService {
    inner: CoreLocationService,
    pending: bool,
}

impl LocationService {
    pub fn new(cache_path: Option<PathBuf>, _cx: &mut Context<Self>) -> Self {
        Self {
            inner: CoreLocationService::new(cache_path),
            pending: false,
        }
    }

    pub fn snapshot(&self) -> LocationSnapshot {
        self.inner.snapshot(self.pending)
    }

    pub fn is_pending(&self) -> bool {
        self.pending
    }

    /// Starts a background location request if none is already running.
    ///
    /// When `force_refresh` is false and the automatic cache is still fresh,
    /// this returns without touching the network. Cache updates notify all
    /// observed views after the background task finishes.
    pub fn request_location(&mut self, request: LocationRequest, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        if !request.force_refresh && self.inner.has_fresh_auto() {
            cx.notify();
            return;
        }

        self.pending = true;
        cx.notify();

        let inner = self.inner.clone();
        let task = cx.background_spawn(async move { inner.request_location(request) });
        cx.spawn(async move |this, cx| {
            let _ = task.await;
            let _ = this.update(cx, |service, cx| {
                service.pending = false;
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_manual_location(
        &mut self,
        input: ManualLocationInput,
        cx: &mut Context<Self>,
    ) -> Result<Location, LocationError> {
        let result = self.inner.set_manual_location(input);
        cx.notify();
        result
    }

    pub fn clear_manual_location(&mut self, cx: &mut Context<Self>) -> Result<(), LocationError> {
        let result = self.inner.clear_manual_location();
        cx.notify();
        result
    }
}
