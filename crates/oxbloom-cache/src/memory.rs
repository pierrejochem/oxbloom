//! [`MemoryStore`], the in-process store on `moka`.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use moka::Expiry;
use moka::future::Cache as Moka;

use crate::{CacheError, CacheStore};

/// A stored value with its own time to live. Cloning it does not copy the bytes.
#[derive(Clone)]
struct Entry {
    value: Arc<[u8]>,
    ttl: Duration,
}

/// Gives every entry the time to live of its last write.
struct EntryTtl;

impl Expiry<String, Entry> for EntryTtl {
    fn expire_after_create(&self, _: &String, entry: &Entry, _: Instant) -> Option<Duration> {
        Some(entry.ttl)
    }

    // The default keeps the rest of the old time to live.
    fn expire_after_update(
        &self,
        _: &String,
        entry: &Entry,
        _: Instant,
        _: Option<Duration>,
    ) -> Option<Duration> {
        Some(entry.ttl)
    }
}

/// The store of `cache.type = "memory"`: one bounded cache per cache name, in this process.
///
/// Each cache holds about `max_entries` entries. A full cache evicts in the background and can
/// refuse a new entry that is used less than the ones it holds, so a value that was just put is
/// not certain to be there. The `Debug` output shows the bounds, never a key or a value.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use oxbloom_cache::{CacheStore, MemoryStore};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), oxbloom_cache::CacheError> {
/// let store = MemoryStore::new(100);
/// store.put("users", "1", b"ann".to_vec(), Duration::from_secs(60)).await?;
/// assert_eq!(store.get("users", "1").await?, Some(b"ann".to_vec()));
/// store.clear("users").await?;
/// assert_eq!(store.get("users", "1").await?, None);
/// # Ok(())
/// # }
/// ```
pub struct MemoryStore {
    max_entries: u64,
    overrides: BTreeMap<String, u64>,
    // Never locked across an await.
    caches: RwLock<HashMap<String, Moka<String, Entry>>>,
}

impl MemoryStore {
    /// A store whose caches hold at most `max_entries` entries each.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_cache::MemoryStore;
    ///
    /// let store = MemoryStore::new(10_000);
    /// assert!(format!("{store:?}").contains("10000"));
    /// ```
    pub fn new(max_entries: u64) -> Self {
        Self {
            max_entries,
            overrides: BTreeMap::new(),
            caches: RwLock::default(),
        }
    }

    /// Bounds the cache `name` by `max_entries` instead. It has no effect on a cache that
    /// already holds entries, so call it while building the store.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_cache::MemoryStore;
    ///
    /// let store = MemoryStore::new(10_000).with_max_entries("sessions", 50);
    /// assert!(format!("{store:?}").contains("sessions"));
    /// ```
    #[must_use]
    pub fn with_max_entries(mut self, name: impl Into<String>, max_entries: u64) -> Self {
        self.overrides.insert(name.into(), max_entries);
        self
    }

    fn existing(&self, name: &str) -> Option<Moka<String, Entry>> {
        self.caches
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .cloned()
    }

    fn cache(&self, name: &str) -> Moka<String, Entry> {
        if let Some(cache) = self.existing(name) {
            return cache;
        }
        let max_entries = *self.overrides.get(name).unwrap_or(&self.max_entries);
        self.caches
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(name.to_string())
            .or_insert_with(|| {
                Moka::builder()
                    .max_capacity(max_entries)
                    .expire_after(EntryTtl)
                    .build()
            })
            .clone()
    }
}

// `moka`'s own `Debug` prints the entries.
impl fmt::Debug for MemoryStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryStore")
            .field("max_entries", &self.max_entries)
            .field("overrides", &self.overrides)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl CacheStore for MemoryStore {
    async fn get(&self, cache: &str, key: &str) -> Result<Option<Vec<u8>>, CacheError> {
        let Some(cache) = self.existing(cache) else {
            return Ok(None);
        };
        Ok(cache.get(key).await.map(|entry| entry.value.to_vec()))
    }

    async fn put(
        &self,
        cache: &str,
        key: &str,
        value: Vec<u8>,
        ttl: Duration,
    ) -> Result<(), CacheError> {
        let entry = Entry {
            value: value.into(),
            ttl,
        };
        self.cache(cache).insert(key.to_string(), entry).await;
        Ok(())
    }

    async fn remove(&self, cache: &str, key: &str) -> Result<(), CacheError> {
        if let Some(cache) = self.existing(cache) {
            cache.invalidate(key).await;
        }
        Ok(())
    }

    async fn clear(&self, cache: &str) -> Result<(), CacheError> {
        if let Some(cache) = self.existing(cache) {
            cache.invalidate_all();
        }
        Ok(())
    }
}
