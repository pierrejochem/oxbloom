//! [`CacheManager`], which hands out the named caches.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::{Cache, CacheError, CacheSettings, CacheStore};

/// Hands out the [`Cache`] handles of one store.
///
/// A component takes the manager in its constructor and keeps its caches in fields. Cloning a
/// manager is cheap and the clones share the store.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_cache::{CacheManager, CacheSettings, MemoryStore};
///
/// let manager = CacheManager::new(Arc::new(MemoryStore::new(100)), &CacheSettings::default());
/// assert_eq!(manager.cache("users")?.name(), "users");
/// assert!(manager.cache("users:all").is_err());
/// # Ok::<(), oxbloom_cache::CacheError>(())
/// ```
#[derive(Clone)]
pub struct CacheManager {
    store: Arc<dyn CacheStore>,
    ttl: Duration,
    overrides: Arc<BTreeMap<String, Duration>>,
}

impl CacheManager {
    /// A manager on `store` with the times to live of `settings`. The other settings choose and
    /// bound the store, which the caller builds.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    /// use std::time::Duration;
    /// use oxbloom_cache::{CacheManager, CacheSettings, NoopStore};
    ///
    /// let mut settings = CacheSettings::default();
    /// settings.ttl = Duration::from_secs(30);
    /// let manager = CacheManager::new(Arc::new(NoopStore), &settings);
    /// assert!(format!("{manager:?}").contains("30s"));
    /// ```
    pub fn new(store: Arc<dyn CacheStore>, settings: &CacheSettings) -> Self {
        Self {
            store,
            ttl: settings.ttl,
            overrides: Arc::new(
                settings
                    .caches
                    .iter()
                    .filter_map(|(name, cache)| Some((name.clone(), cache.ttl?)))
                    .collect(),
            ),
        }
    }

    /// The cache `name`. Two handles of one name see the same entries.
    ///
    /// # Errors
    ///
    /// Fails with [`CacheError::Name`] for an empty name or a character other than ASCII
    /// letters, digits, `_`, `.` and `-`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    /// use oxbloom_cache::{CacheError, CacheManager, CacheSettings, NoopStore};
    ///
    /// let manager = CacheManager::new(Arc::new(NoopStore), &CacheSettings::default());
    /// assert!(manager.cache("users.by-id").is_ok());
    /// assert_eq!(manager.cache("users*").unwrap_err(), CacheError::Name);
    /// ```
    pub fn cache(&self, name: &str) -> Result<Cache, CacheError> {
        if !is_valid_name(name) {
            return Err(CacheError::Name);
        }
        let ttl = *self.overrides.get(name).unwrap_or(&self.ttl);
        Ok(Cache::new(name, ttl, self.store.clone()))
    }
}

impl fmt::Debug for CacheManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CacheManager")
            .field("ttl", &self.ttl)
            .field("overrides", &self.overrides)
            .finish_non_exhaustive()
    }
}

pub(crate) fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}
