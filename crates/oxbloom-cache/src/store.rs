//! [`CacheStore`], the storage behind a cache, and [`NoopStore`].

use std::time::Duration;

use async_trait::async_trait;

use crate::CacheError;

/// The storage of all caches, on bytes.
///
/// The `cache` argument is the name of the cache; the same key in two caches names two entries.
/// An application rarely calls a store itself: [`CacheManager`](crate::CacheManager) hands out
/// [`Cache`](crate::Cache) handles, which serialize keys and values. An implementation must not
/// log a key or a value.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use std::time::Duration;
/// use oxbloom_cache::{CacheStore, MemoryStore};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), oxbloom_cache::CacheError> {
/// let store: Arc<dyn CacheStore> = Arc::new(MemoryStore::new(100));
/// store.put("users", "1", b"ann".to_vec(), Duration::from_secs(60)).await?;
/// assert_eq!(store.get("users", "1").await?, Some(b"ann".to_vec()));
/// store.remove("users", "1").await?;
/// assert_eq!(store.get("users", "1").await?, None);
/// # Ok(())
/// # }
/// ```
#[async_trait]
pub trait CacheStore: Send + Sync + 'static {
    /// The stored bytes of `key`, or `None` when there is no live entry.
    async fn get(&self, cache: &str, key: &str) -> Result<Option<Vec<u8>>, CacheError>;

    /// Stores `value` under `key` for `ttl`, replacing an earlier entry and its time to live.
    async fn put(
        &self,
        cache: &str,
        key: &str,
        value: Vec<u8>,
        ttl: Duration,
    ) -> Result<(), CacheError>;

    /// Removes the entry of `key`. A missing entry is not an error.
    async fn remove(&self, cache: &str, key: &str) -> Result<(), CacheError>;

    /// Removes every entry of one cache.
    async fn clear(&self, cache: &str) -> Result<(), CacheError>;
}

/// The store of `cache.type = "none"`: every lookup misses and nothing is stored.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_cache::{CacheManager, CacheSettings, NoopStore};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), oxbloom_cache::CacheError> {
/// let users = CacheManager::new(Arc::new(NoopStore), &CacheSettings::default()).cache("users")?;
/// users.put(&1, "ann").await?;
/// assert_eq!(users.get::<String>(&1).await?, None);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopStore;

#[async_trait]
impl CacheStore for NoopStore {
    async fn get(&self, _: &str, _: &str) -> Result<Option<Vec<u8>>, CacheError> {
        Ok(None)
    }

    async fn put(&self, _: &str, _: &str, _: Vec<u8>, _: Duration) -> Result<(), CacheError> {
        Ok(())
    }

    async fn remove(&self, _: &str, _: &str) -> Result<(), CacheError> {
        Ok(())
    }

    async fn clear(&self, _: &str) -> Result<(), CacheError> {
        Ok(())
    }
}
