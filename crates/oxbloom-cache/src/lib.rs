//! The cache abstraction of Oxbloom.
//!
//! A [`CacheManager`] hands out named [`Cache`] handles. A `Cache` serializes keys and values
//! with `serde_json` and keeps the bytes in a [`CacheStore`]: [`MemoryStore`] in the process,
//! `RedisStore` on a Redis server (feature `redis`), or [`NoopStore`], which stores nothing.
//! [`CacheSettings`] reads the `cache.*` keys. No key and no value appears in a log, an error or
//! `Debug` output of this crate.
//!
//! The attributes [`cacheable`](macro@cacheable) and [`cache_evict`](macro@cache_evict) put a
//! cache around an `async` method.
//!
//! # Examples
//!
//! ```
//! use std::sync::Arc;
//! use oxbloom_cache::{CacheManager, CacheSettings, MemoryStore};
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), oxbloom_cache::CacheError> {
//! let settings = CacheSettings::default();
//! let store = Arc::new(MemoryStore::new(settings.max_entries));
//! let users = CacheManager::new(store, &settings).cache("users")?;
//!
//! // The first call runs the loader, the second one finds its value.
//! let name = users.get_or_load(&1, async { Ok::<_, String>("ann".to_string()) }).await;
//! assert_eq!(name.as_deref(), Ok("ann"));
//! let name = users.get_or_load(&1, async { Err::<String, _>("not asked".to_string()) }).await;
//! assert_eq!(name, Ok("ann".to_string()));
//! # Ok(())
//! # }
//! ```

mod cache;
mod error;
mod macro_support;
mod manager;
mod memory;
#[cfg(feature = "redis")]
mod redis;
mod settings;
mod store;

pub use cache::Cache;
pub use error::CacheError;
pub use manager::CacheManager;
pub use memory::MemoryStore;
pub use oxbloom_macros::{cache_evict, cacheable};
#[cfg(feature = "redis")]
pub use redis::RedisStore;
pub use settings::{CacheOverride, CacheSettings, CacheType, PROPERTIES};
pub use store::{CacheStore, NoopStore};

/// Support for the code `#[cacheable]` and `#[cache_evict]` generate; not a stable API.
#[doc(hidden)]
pub mod __private {
    pub use crate::macro_support::{Eviction, Load, never};
}
