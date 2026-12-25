//! [`RedisStore`], the store on Redis.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use oxbloom_redis::RedisConnection;
use oxbloom_redis::redis::{self, RedisError};

use crate::{CacheError, CacheStore};

/// The longest `PX` that is sent. The server refuses an expiry whose time does not fit in an
/// `i64` of milliseconds, and `Duration::MAX` means no limit. This is over 30 000 years.
const MAX_TTL_MS: u64 = 1_000_000_000_000_000;

/// How many keys the server looks at for one `SCAN` of `clear`.
const SCAN_COUNT: usize = 500;

/// The store of `cache.type = "redis"`, shared by all instances of an application.
///
/// Each entry is one key: the prefix, the cache name, `:` and the serialized key. Redis expires
/// the keys. A `ttl` under one millisecond removes the entry and writes nothing. Whoever can
/// write to the server can change what a cache returns.
///
/// [`clear`](CacheStore::clear) scans the database for the keys of one cache, so it takes time
/// on a large one, and entries written while it runs can survive. The cache name must hold no
/// `:`, as the names of a [`CacheManager`](crate::CacheManager) do not.
///
/// Each command is limited to `redis.command-timeout` by the connection and fails with
/// [`CacheError::Store`], which carries no Redis text. `Debug` shows neither the URL, the
/// prefix nor a key.
///
/// # Examples
///
/// ```no_run
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use std::time::Duration;
/// use oxbloom_cache::{CacheStore, RedisStore};
/// use oxbloom_config::Config;
/// use oxbloom_redis::{RedisClient, RedisSettings};
///
/// let config = Config::from_str("[redis]\nurl = \"redis://localhost\"")?;
/// let client = RedisClient::build(&RedisSettings::from_config(&config)?, None)?;
/// let store = RedisStore::new(client.connection(), "oxbloom:cache:");
/// store.put("users", "1", b"ann".to_vec(), Duration::from_secs(60)).await?;
/// assert_eq!(store.get("users", "1").await?, Some(b"ann".to_vec()));
/// store.clear("users").await?;
/// assert_eq!(store.get("users", "1").await?, None);
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct RedisStore {
    connection: RedisConnection,
    key_prefix: String,
}

impl RedisStore {
    /// A store on `connection` that puts `key_prefix` before each cache name.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use oxbloom_cache::RedisStore;
    /// use oxbloom_config::Config;
    /// use oxbloom_redis::{RedisClient, RedisSettings};
    ///
    /// let config = Config::from_str("[redis]\nurl = \"redis://localhost\"")?;
    /// let client = RedisClient::build(&RedisSettings::from_config(&config)?, None)?;
    /// // Creating the store opens no connection and needs no server.
    /// let store = RedisStore::new(client.connection(), "app:");
    /// assert!(!format!("{store:?}").contains("localhost"));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn new(connection: RedisConnection, key_prefix: impl Into<String>) -> Self {
        Self {
            connection,
            key_prefix: key_prefix.into(),
        }
    }

    fn key(&self, cache: &str, key: &str) -> String {
        format!("{}{cache}:{key}", self.key_prefix)
    }

    /// The `SCAN` pattern of the keys of `cache`, with the prefix and the name taken literally.
    fn pattern(&self, cache: &str) -> String {
        let mut pattern = String::new();
        for c in self.key_prefix.chars().chain(cache.chars()) {
            if matches!(c, '*' | '?' | '[' | ']' | '\\') {
                pattern.push('\\');
            }
            pattern.push(c);
        }
        pattern.push_str(":*");
        pattern
    }
}

// The Redis text can quote a key or a value, so it is dropped.
fn failed(_: RedisError) -> CacheError {
    CacheError::Store
}

impl fmt::Debug for RedisStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisStore").finish_non_exhaustive()
    }
}

#[async_trait]
impl CacheStore for RedisStore {
    async fn get(&self, cache: &str, key: &str) -> Result<Option<Vec<u8>>, CacheError> {
        redis::cmd("GET")
            .arg(self.key(cache, key))
            .query_async(&mut self.connection.clone())
            .await
            .map_err(failed)
    }

    async fn put(
        &self,
        cache: &str,
        key: &str,
        value: Vec<u8>,
        ttl: Duration,
    ) -> Result<(), CacheError> {
        let ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
        // The server refuses `PX 0`.
        if ms == 0 {
            return self.remove(cache, key).await;
        }
        redis::cmd("SET")
            .arg(self.key(cache, key))
            .arg(value)
            .arg("PX")
            .arg(ms.min(MAX_TTL_MS))
            .exec_async(&mut self.connection.clone())
            .await
            .map_err(failed)
    }

    async fn remove(&self, cache: &str, key: &str) -> Result<(), CacheError> {
        redis::cmd("UNLINK")
            .arg(self.key(cache, key))
            .exec_async(&mut self.connection.clone())
            .await
            .map_err(failed)
    }

    async fn clear(&self, cache: &str) -> Result<(), CacheError> {
        let pattern = self.pattern(cache);
        let mut connection = self.connection.clone();
        let mut cursor = 0u64;
        loop {
            // The keys are bytes: another program can write one that is not UTF-8.
            let (next, keys): (u64, Vec<Vec<u8>>) = redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg(&pattern)
                .arg("COUNT")
                .arg(SCAN_COUNT)
                .query_async(&mut connection)
                .await
                .map_err(failed)?;
            if !keys.is_empty() {
                redis::cmd("UNLINK")
                    .arg(keys)
                    .exec_async(&mut connection)
                    .await
                    .map_err(failed)?;
            }
            if next == 0 {
                return Ok(());
            }
            cursor = next;
        }
    }
}
