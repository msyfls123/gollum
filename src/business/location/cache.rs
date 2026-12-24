use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::model::{Location, LocationSnapshot};

pub const LOCATION_CACHE_FILE_NAME: &str = "location.json";
pub const LOCATION_CACHE_VERSION: u32 = 1;
pub const LOCATION_CACHE_TTL_SECS: i64 = 30 * 60;

pub fn location_cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join(LOCATION_CACHE_FILE_NAME)
}

/// Shared in-memory location state, optionally persisted to `location.json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocationCache {
    pub auto: Option<Location>,
    pub manual: Option<Location>,
    pub last_request_at: Option<i64>,
    pub last_error: Option<String>,
}

impl LocationCache {
    pub fn current(&self) -> Option<&Location> {
        self.manual.as_ref().or(self.auto.as_ref())
    }

    pub fn is_manual(&self) -> bool {
        self.manual.is_some()
    }

    pub fn auto_is_fresh(&self, now: i64, ttl_secs: i64) -> bool {
        self.auto.as_ref().is_some_and(|location| {
            let ttl_secs = ttl_secs.max(0);
            now >= location.updated_at && now - location.updated_at < ttl_secs
        })
    }

    pub fn set_auto(&mut self, location: Location) {
        self.auto = Some(location);
        self.last_error = None;
    }

    pub fn set_manual(&mut self, location: Location) {
        self.manual = Some(location);
        self.last_error = None;
    }

    pub fn clear_manual(&mut self) {
        self.manual = None;
        self.last_error = None;
    }

    pub fn record_error(&mut self, error: impl Into<String>) {
        self.last_error = Some(error.into());
    }

    pub fn snapshot(&self, pending: bool) -> LocationSnapshot {
        LocationSnapshot {
            current: self.current().cloned(),
            auto: self.auto.clone(),
            manual: self.is_manual(),
            pending,
            last_request_at: self.last_request_at,
            last_error: self.last_error.clone(),
        }
    }

    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = fs::read(path) else {
            return Self::default();
        };
        let Ok(persisted) = serde_json::from_slice::<PersistedLocationCache>(&bytes) else {
            return Self::default();
        };
        if persisted.version != LOCATION_CACHE_VERSION {
            return Self::default();
        }

        let manual = persisted.manual.filter(Location::is_valid);
        let auto = persisted.auto.filter(Location::is_valid);
        let last_request_at = auto.as_ref().map(|location| location.updated_at);

        Self {
            auto,
            manual,
            last_request_at,
            last_error: None,
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let parent = path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "location cache path has no parent directory",
            )
        })?;
        fs::create_dir_all(parent)?;
        set_mode(parent, 0o700)?;

        let persisted = PersistedLocationCache {
            version: LOCATION_CACHE_VERSION,
            manual: self.manual.clone(),
            auto: self.auto.clone(),
        };
        let json = serde_json::to_vec_pretty(&persisted)
            .map_err(|error| io::Error::new(io::ErrorKind::Other, error))?;
        let tmp_path = path.with_extension("json.tmp");
        fs::write(&tmp_path, json)?;
        set_mode(&tmp_path, 0o600)?;

        if path.exists() {
            fs::remove_file(path)?;
        }
        fs::rename(&tmp_path, path)?;
        set_mode(path, 0o600)?;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedLocationCache {
    version: u32,
    #[serde(default)]
    manual: Option<Location>,
    #[serde(default)]
    auto: Option<Location>,
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::business::location::model::LocationSource;

    fn location(latitude: f64, longitude: f64) -> Location {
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
            updated_at: 1_700_000_000,
        }
    }

    #[test]
    fn manual_location_takes_precedence_over_automatic_location() {
        let mut cache = LocationCache::default();
        cache.set_auto(location(37.7749, -122.4194));
        assert_eq!(cache.current().unwrap().latitude, 37.7749);
        assert!(!cache.is_manual());

        cache.set_manual(location(31.2304, 121.4737));
        assert_eq!(cache.current().unwrap().latitude, 31.2304);
        assert!(cache.is_manual());

        cache.clear_manual();
        assert_eq!(cache.current().unwrap().latitude, 37.7749);
        assert!(!cache.is_manual());
    }

    #[test]
    fn checks_automatic_cache_ttl() {
        let cache = LocationCache {
            auto: Some(location(37.7749, -122.4194)),
            ..Default::default()
        };
        let updated_at = cache.auto.as_ref().unwrap().updated_at;
        assert!(cache.auto_is_fresh(updated_at, 60));
        assert!(cache.auto_is_fresh(updated_at + 59, 60));
        assert!(!cache.auto_is_fresh(updated_at + 60, 60));
        assert!(!cache.auto_is_fresh(updated_at - 1, 60));
    }

    #[test]
    fn persists_and_restores_cache() {
        let temp = tempfile::tempdir().unwrap();
        let path = location_cache_path(temp.path());

        let mut cache = LocationCache::default();
        cache.set_auto(location(37.7749, -122.4194));
        cache.set_manual(location(31.2304, 121.4737));
        cache.save(&path).unwrap();

        let loaded = LocationCache::load(&path);
        assert_eq!(loaded.auto, cache.auto);
        assert_eq!(loaded.manual, cache.manual);
    }

    #[test]
    fn ignores_missing_corrupt_or_invalid_cache() {
        let temp = tempfile::tempdir().unwrap();
        let path = location_cache_path(temp.path());

        assert_eq!(LocationCache::load(&path), LocationCache::default());

        fs::write(&path, b"not json").unwrap();
        assert_eq!(LocationCache::load(&path), LocationCache::default());

        fs::write(
            &path,
            br#"{"version":99,"auto":{"latitude":1,"longitude":2,"source":"manual","updatedAt":1}}"#,
        )
        .unwrap();
        assert_eq!(LocationCache::load(&path), LocationCache::default());

        fs::write(
            &path,
            br#"{"version":1,"manual":{"latitude":999,"longitude":2,"source":"manual","updatedAt":1}}"#,
        )
        .unwrap();
        let loaded = LocationCache::load(&path);
        assert!(loaded.manual.is_none());
        assert!(loaded.auto.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn restricts_cache_file_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let path = location_cache_path(temp.path());
        let cache = LocationCache {
            manual: Some(location(31.2304, 121.4737)),
            ..Default::default()
        };
        cache.save(&path).unwrap();

        let dir_mode = fs::metadata(temp.path()).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }
}
