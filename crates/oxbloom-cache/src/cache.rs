//! [`Cache`], the handle of one named cache.
//!
//! The methods that take a key or a value are plain functions returning a future: they
//! serialize before the future exists. The futures of [`Cache::evict`] and
//! [`Cache::get_or_load`] do not borrow the key, though a key type that holds references keeps
//! those borrowed. The futures of [`Cache::get`] and [`Cache::put`] borrow the
//! key and the value as far as the compiler is concerned, although they read neither.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{CacheError, CacheStore};

/// A named cache of one [`CacheManager`](crate::CacheManager).
///
/// A key is any [`Serialize`] value, so a tuple works. Its JSON form is the key, so a type
/// whose serialization has no fixed order, such as a `HashMap`, is unfit. A value is stored as
/// JSON too; one that cannot be read back as the asked type counts as a miss.
///
/// An entry lives until its time to live ends or it is evicted. Cloning a cache is cheap, and
/// the `Debug` output shows no key and no value.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_cache::{CacheManager, CacheSettings, MemoryStore};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), oxbloom_cache::CacheError> {
/// let manager = CacheManager::new(Arc::new(MemoryStore::new(100)), &CacheSettings::default());
/// let prices = manager.cache("prices")?;
/// prices.put(&("EUR", 7), &250).await?;
/// assert_eq!(prices.get::<u32>(&("EUR", 7)).await?, Some(250));
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Cache {
    name: Arc<str>,
    ttl: Duration,
    store: Arc<dyn CacheStore>,
}

impl Cache {
    pub(crate) fn new(name: &str, ttl: Duration, store: Arc<dyn CacheStore>) -> Self {
        Self {
            name: name.into(),
            ttl,
            store,
        }
    }

    /// The name of the cache.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use oxbloom_cache::{CacheManager, CacheSettings, NoopStore};
    /// let manager = CacheManager::new(Arc::new(NoopStore), &CacheSettings::default());
    /// assert_eq!(manager.cache("users")?.name(), "users");
    /// # Ok::<(), oxbloom_cache::CacheError>(())
    /// ```
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The value of `key`, or `None` when there is no entry or it is not a `T`.
    ///
    /// # Errors
    ///
    /// [`CacheError::Key`] when the key cannot be serialized, and the error of the store.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use oxbloom_cache::{CacheManager, CacheSettings, MemoryStore};
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), oxbloom_cache::CacheError> {
    /// # let manager = CacheManager::new(Arc::new(MemoryStore::new(9)), &CacheSettings::default());
    /// let users = manager.cache("users")?;
    /// users.put(&1, "ann").await?;
    /// assert_eq!(users.get::<String>(&1).await?.as_deref(), Some("ann"));
    /// assert_eq!(users.get::<String>(&2).await?, None);
    /// // A value of another shape is a miss.
    /// assert_eq!(users.get::<u32>(&1).await?, None);
    /// # Ok(())
    /// # }
    /// ```
    pub fn get<T: DeserializeOwned>(
        &self,
        key: &(impl Serialize + ?Sized),
    ) -> impl Future<Output = Result<Option<T>, CacheError>> {
        let key = encode_key(key);
        async move {
            let bytes = self.store.get(&self.name, &key?).await?;
            Ok(bytes.and_then(|bytes| self.decode(&bytes)))
        }
    }

    /// Stores `value` under `key` for the time to live of the cache.
    ///
    /// # Errors
    ///
    /// [`CacheError::Key`] or [`CacheError::Value`] when the key or the value cannot be
    /// serialized, and the error of the store.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use oxbloom_cache::{CacheManager, CacheSettings, MemoryStore};
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), oxbloom_cache::CacheError> {
    /// # let manager = CacheManager::new(Arc::new(MemoryStore::new(9)), &CacheSettings::default());
    /// let users = manager.cache("users")?;
    /// users.put(&1, "ann").await?;
    /// users.put(&1, "bob").await?;
    /// assert_eq!(users.get::<String>(&1).await?.as_deref(), Some("bob"));
    /// # Ok(())
    /// # }
    /// ```
    pub fn put(
        &self,
        key: &(impl Serialize + ?Sized),
        value: &(impl Serialize + ?Sized),
    ) -> impl Future<Output = Result<(), CacheError>> {
        let key = encode_key(key);
        let value = encode_value(value);
        async move { self.store.put(&self.name, &key?, value?, self.ttl).await }
    }

    /// Removes the entry of `key`. A missing entry is not an error.
    ///
    /// # Errors
    ///
    /// [`CacheError::Key`] when the key cannot be serialized, and the error of the store.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use oxbloom_cache::{CacheManager, CacheSettings, MemoryStore};
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), oxbloom_cache::CacheError> {
    /// # let manager = CacheManager::new(Arc::new(MemoryStore::new(9)), &CacheSettings::default());
    /// let users = manager.cache("users")?;
    /// users.put(&1, "ann").await?;
    /// users.evict(&1).await?;
    /// assert_eq!(users.get::<String>(&1).await?, None);
    /// # Ok(())
    /// # }
    /// ```
    pub fn evict<'a, K: Serialize + ?Sized>(
        &'a self,
        key: &K,
    ) -> impl Future<Output = Result<(), CacheError>> + use<'a, K> {
        let key = encode_key(key);
        async move { self.remove(key).await }
    }

    /// [`evict`](Self::evict) with a serialized key, or the error of serializing it.
    pub(crate) async fn remove(&self, key: Result<String, CacheError>) -> Result<(), CacheError> {
        self.store.remove(&self.name, &key?).await
    }

    /// Removes every entry of this cache.
    ///
    /// # Errors
    ///
    /// The error of the store.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use oxbloom_cache::{CacheManager, CacheSettings, MemoryStore};
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), oxbloom_cache::CacheError> {
    /// # let manager = CacheManager::new(Arc::new(MemoryStore::new(9)), &CacheSettings::default());
    /// let users = manager.cache("users")?;
    /// users.put(&1, "ann").await?;
    /// users.clear().await?;
    /// assert_eq!(users.get::<String>(&1).await?, None);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn clear(&self) -> Result<(), CacheError> {
        self.store.clear(&self.name).await
    }

    /// The cached value of `key`, or else the result of `loader`, whose `Ok` value is stored.
    ///
    /// The result is that of the loader, never a cache error: a failing cache is logged and
    /// the loader's value is used. After a failed lookup nothing is stored. The loader is not
    /// polled on a hit. Callers that miss at the same time each run their loader.
    ///
    /// The future is `Send` when `loader`, `T` and `E` are.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use oxbloom_cache::{CacheManager, CacheSettings, MemoryStore};
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), oxbloom_cache::CacheError> {
    /// # let manager = CacheManager::new(Arc::new(MemoryStore::new(9)), &CacheSettings::default());
    /// let users = manager.cache("users")?;
    /// let failed = users.get_or_load(&1, async { Err::<String, _>("database down") }).await;
    /// assert_eq!(failed, Err("database down"));
    ///
    /// let loaded = users.get_or_load(&1, async { Ok::<_, &str>("ann".to_string()) }).await;
    /// assert_eq!(loaded, Ok("ann".to_string()));
    /// assert_eq!(users.get::<String>(&1).await?.as_deref(), Some("ann"));
    /// # Ok(())
    /// # }
    /// ```
    pub fn get_or_load<'a, K, T, E, F>(
        &'a self,
        key: &K,
        loader: F,
    ) -> impl Future<Output = Result<T, E>> + use<'a, K, T, E, F>
    where
        K: Serialize + ?Sized,
        T: Serialize + DeserializeOwned,
        F: Future<Output = Result<T, E>>,
    {
        self.load(encode_key(key), loader)
    }

    /// [`get_or_load`](Self::get_or_load) with a serialized key, or the error of serializing it.
    pub(crate) async fn load<T, E, F>(
        &self,
        key: Result<String, CacheError>,
        loader: F,
    ) -> Result<T, E>
    where
        T: Serialize + DeserializeOwned,
        F: Future<Output = Result<T, E>>,
    {
        // `None` when the value must not be stored: no key, or a failed lookup.
        let key = match key {
            Ok(key) => match self.store.get(&self.name, &key).await {
                Ok(bytes) => {
                    if let Some(value) = bytes.and_then(|bytes| self.decode(&bytes)) {
                        return Ok(value);
                    }
                    Some(key)
                }
                Err(_) => {
                    tracing::warn!(cache = %self.name, "the cache lookup failed");
                    None
                }
            },
            Err(_) => {
                tracing::warn!(cache = %self.name, "the cache key could not be serialized");
                None
            }
        };
        let value = loader.await?;
        if let Some(key) = key {
            // Encoded before the await, so the future needs no `T: Sync`.
            match encode_value(&value) {
                Ok(bytes) => {
                    if self
                        .store
                        .put(&self.name, &key, bytes, self.ttl)
                        .await
                        .is_err()
                    {
                        tracing::warn!(cache = %self.name, "the value could not be cached");
                    }
                }
                Err(_) => {
                    tracing::warn!(cache = %self.name, "the value could not be serialized");
                }
            }
        }
        Ok(value)
    }

    fn decode<T: DeserializeOwned>(&self, bytes: &[u8]) -> Option<T> {
        let value = serde_json::from_slice(bytes).ok();
        if value.is_none() {
            tracing::warn!(cache = %self.name, "a cached value could not be read");
        }
        value
    }
}

impl fmt::Debug for Cache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cache")
            .field("name", &self.name)
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

// The `serde_json` error can quote the data, so it is dropped.
pub(crate) fn encode_key(key: &(impl Serialize + ?Sized)) -> Result<String, CacheError> {
    serde_json::to_string(key).map_err(|_| CacheError::Key)
}

fn encode_value(value: &(impl Serialize + ?Sized)) -> Result<Vec<u8>, CacheError> {
    serde_json::to_vec(value).map_err(|_| CacheError::Value)
}
