use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{AppContext as _, Context};

use super::cache::{LOCATION_CACHE_TTL_SECS, LocationCache};
use super::ipinfo::IpInfoProvider;
use super::model::{
    Location, LocationError, LocationSnapshot, LocationSource, ManualLocationInput,
};
use super::provider::{LocationProvider, LocationRequest};

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// Pure, thread-safe location core used by the GPUI entity and unit tests.
pub(crate) struct LocationCore {
    cache_path: Option<PathBuf>,
    provider: Arc<dyn LocationProvider>,
    cache: Mutex<LocationCache>,
    request_lock: Mutex<()>,
}

impl LocationCore {
    fn new(cache_path: Option<PathBuf>) -> Self {
        Self::with_provider(cache_path, Arc::new(IpInfoProvider::new()))
    }

    pub(crate) fn with_provider(
        cache_path: Option<PathBuf>,
        provider: Arc<dyn LocationProvider>,
    ) -> Self {
        let cache = cache_path
            .as_ref()
            .map(|path| LocationCache::load(path))
            .unwrap_or_default();
        Self {
            cache_path,
            provider,
            cache: Mutex::new(cache),
            request_lock: Mutex::new(()),
        }
    }

    fn lock_cache(&self) -> MutexGuard<'_, LocationCache> {
        self.cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_request(&self) -> MutexGuard<'_, ()> {
        self.request_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn snapshot(&self, pending: bool) -> LocationSnapshot {
        self.lock_cache().snapshot(pending)
    }

    fn has_fresh_auto(&self, now: i64) -> bool {
        self.lock_cache()
            .auto_is_fresh(now, LOCATION_CACHE_TTL_SECS)
    }

    fn save_cache(&self, cache: &LocationCache) -> io::Result<()> {
        match &self.cache_path {
            Some(path) => cache.save(path),
            None => Ok(()),
        }
    }

    fn request_location(&self, request: LocationRequest) -> Result<Location, LocationError> {
        let _request_guard = self.lock_request();

        if !request.force_refresh {
            let cache = self.lock_cache();
            if cache.auto_is_fresh(now_unix_secs(), LOCATION_CACHE_TTL_SECS) {
                if let Some(auto) = cache.auto.clone() {
                    return Ok(auto);
                }
            }
        }

        match self.provider.fetch(&request) {
            Ok(mut location) => {
                location.source = self.provider.source();
                if location.updated_at <= 0 {
                    location.updated_at = now_unix_secs();
                }
                let mut cache = self.lock_cache();
                cache.set_auto(location.clone());
                cache.last_request_at = Some(location.updated_at);
                if let Err(error) = self.save_cache(&cache) {
                    let storage_error = LocationError::Storage(error.to_string());
                    cache.record_error(storage_error.to_string());
                    return Err(storage_error);
                }
                Ok(location)
            }
            Err(error) => {
                let mut cache = self.lock_cache();
                cache.record_error(error.to_string());
                Err(error)
            }
        }
    }

    fn set_manual_location(&self, input: ManualLocationInput) -> Result<Location, LocationError> {
        Location::validate_coordinates(input.latitude, input.longitude)?;
        let location = Location {
            latitude: input.latitude,
            longitude: input.longitude,
            label: input.label,
            city: None,
            region: None,
            country: None,
            postal_code: None,
            timezone: None,
            org: None,
            ip: None,
            accuracy_m: None,
            source: LocationSource::Manual,
            updated_at: now_unix_secs(),
        };

        let mut cache = self.lock_cache();
        let previous = cache.manual.clone();
        cache.set_manual(location.clone());
        if let Err(error) = self.save_cache(&cache) {
            cache.manual = previous;
            let storage_error = LocationError::Storage(error.to_string());
            cache.record_error(storage_error.to_string());
            return Err(storage_error);
        }
        Ok(location)
    }

    fn clear_manual_location(&self) -> Result<(), LocationError> {
        let mut cache = self.lock_cache();
        let previous = cache.manual.take();
        cache.last_error = None;
        if let Err(error) = self.save_cache(&cache) {
            cache.manual = previous;
            let storage_error = LocationError::Storage(error.to_string());
            cache.record_error(storage_error.to_string());
            return Err(storage_error);
        }
        Ok(())
    }
}

/// Application-wide shared location service.
///
/// Stored as a GPUI entity in `AppController` so all windows observe the same
/// cache and update when a request completes or the manual override changes.
pub struct LocationService {
    core: Arc<LocationCore>,
    pending: bool,
}

impl LocationService {
    pub fn new(cache_path: Option<PathBuf>, _cx: &mut Context<Self>) -> Self {
        Self {
            core: Arc::new(LocationCore::new(cache_path)),
            pending: false,
        }
    }

    pub fn snapshot(&self) -> LocationSnapshot {
        self.core.snapshot(self.pending)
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
        if !request.force_refresh && self.core.has_fresh_auto(now_unix_secs()) {
            cx.notify();
            return;
        }

        self.pending = true;
        cx.notify();

        let core = self.core.clone();
        let task = cx.background_spawn(async move { core.request_location(request) });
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
        let result = self.core.set_manual_location(input);
        cx.notify();
        result
    }

    pub fn clear_manual_location(&mut self, cx: &mut Context<Self>) -> Result<(), LocationError> {
        let result = self.core.clear_manual_location();
        cx.notify();
        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;
    use crate::business::location::cache::location_cache_path;
    use crate::business::location::model::LocationSource;

    struct FakeProvider {
        calls: AtomicUsize,
        fail: AtomicBool,
        location: Location,
    }

    impl FakeProvider {
        fn new(location: Location) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                fail: AtomicBool::new(false),
                location,
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl LocationProvider for FakeProvider {
        fn source(&self) -> LocationSource {
            LocationSource::IpInfo
        }

        fn fetch(&self, _request: &LocationRequest) -> Result<Location, LocationError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                return Err(LocationError::Network("offline".into()));
            }
            Ok(self.location.clone())
        }
    }

    fn sample_location(latitude: f64, longitude: f64) -> Location {
        Location {
            latitude,
            longitude,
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
            updated_at: now_unix_secs(),
        }
    }

    #[test]
    fn caches_automatic_location_and_honors_ttl() {
        let temp = tempfile::tempdir().unwrap();
        let path = location_cache_path(temp.path());
        let provider = Arc::new(FakeProvider::new(sample_location(37.7749, -122.4194)));
        let core = LocationCore::with_provider(Some(path), provider.clone());

        let cached = core.request_location(LocationRequest::cached()).unwrap();
        assert_eq!(cached.latitude, 37.7749);
        assert_eq!(provider.calls(), 1);

        let from_cache = core.request_location(LocationRequest::cached()).unwrap();
        assert_eq!(from_cache.latitude, 37.7749);
        assert_eq!(provider.calls(), 1);

        core.request_location(LocationRequest::force_refresh()).unwrap();
        assert_eq!(provider.calls(), 2);
    }

    #[test]
    fn failure_keeps_previous_automatic_location() {
        let temp = tempfile::tempdir().unwrap();
        let path = location_cache_path(temp.path());
        let provider = Arc::new(FakeProvider::new(sample_location(37.7749, -122.4194)));
        let core = LocationCore::with_provider(Some(path), provider.clone());

        core.request_location(LocationRequest::force_refresh()).unwrap();
        provider.fail.store(true, Ordering::SeqCst);
        let error = core
            .request_location(LocationRequest::force_refresh())
            .unwrap_err();
        assert!(matches!(error, LocationError::Network(_)));
        let snapshot = core.snapshot(false);
        assert_eq!(snapshot.current.unwrap().latitude, 37.7749);
        assert!(snapshot.last_error.is_some());
    }

    #[test]
    fn manual_location_overrides_automatic_until_cleared() {
        let temp = tempfile::tempdir().unwrap();
        let path = location_cache_path(temp.path());
        let provider = Arc::new(FakeProvider::new(sample_location(37.7749, -122.4194)));
        let core = LocationCore::with_provider(Some(path), provider.clone());

        core.request_location(LocationRequest::force_refresh()).unwrap();
        let manual = core
            .set_manual_location(ManualLocationInput::new(31.2304, 121.4737, Some("Shanghai".into())).unwrap())
            .unwrap();
        assert_eq!(manual.source, LocationSource::Manual);
        assert_eq!(core.snapshot(false).current.unwrap().label.as_deref(), Some("Shanghai"));

        core.request_location(LocationRequest::force_refresh()).unwrap();
        let snapshot = core.snapshot(false);
        assert!(snapshot.manual);
        assert_eq!(snapshot.current.unwrap().latitude, 31.2304);

        core.clear_manual_location().unwrap();
        let snapshot = core.snapshot(false);
        assert!(!snapshot.manual);
        assert_eq!(snapshot.current.unwrap().latitude, 37.7749);
    }
}
