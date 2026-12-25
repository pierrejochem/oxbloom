//! `CacheAutoConfiguration`: the `CacheManager` of the `cache.*` keys and the store behind it.

use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use oxbloom_cache::{
    CacheError, CacheManager, CacheSettings, CacheStore, CacheType, MemoryStore, NoopStore,
};
use oxbloom_config::{Config, ConfigError};
use oxbloom_di::{Conditions, Configuration, ContainerBuilder, DiError, component};
#[cfg(feature = "cache-redis")]
use oxbloom_redis::RedisConnection;

use crate::autoconfig::{AutoConfiguration, ConfigRef};
use crate::metadata::PropertyMetadata;

/// Registers the `CacheManager` of the `cache.*` keys and its store.
///
/// Available with the cargo feature `cache`. The group runs when the configuration has a
/// `cache` section (the condition `on_property("cache")`). It registers:
///
/// - the [`CacheSettings`] of the `cache.*` keys. An unknown key or a bad value fails the build
///   with `DiError::Creation` whose source is the `ConfigError` naming the full key;
/// - the `dyn CacheStore` of `cache.type`, unless the application registered one: `memory` (the
///   default) bounds each cache by `cache.max-entries` or `cache.caches.<name>.max-entries`,
///   `none` stores nothing, and `redis` (feature `cache-redis`) keeps the entries below
///   `cache.redis.key-prefix` on the `RedisConnection` bean, so it needs a `redis` section and
///   `RedisAutoConfiguration`. Without the feature, or without a connection, `redis` fails the
///   build on `cache.type`;
/// - the [`CacheManager`] on that store, unless the application registered one. A component
///   takes it in its constructor.
///
/// # Examples
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use oxbloom_boot::{
///     AutoConfiguration, Banner, CacheAutoConfiguration, OxbloomApplication, RunListener,
/// };
/// use oxbloom_cache::CacheManager;
/// use oxbloom_config::Config;
/// use oxbloom_di::Container;
///
/// /// Whether the manager bean exists when the context is ready.
/// #[derive(Clone, Default)]
/// struct Seen(Arc<Mutex<bool>>);
/// impl RunListener for Seen {
///     fn context_ready(&self, c: &Container) {
///         *self.0.lock().unwrap() = c.get::<CacheManager>().is_ok();
///     }
/// }
///
/// # tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
/// let run = |toml: &str, seen: Seen| {
///     OxbloomApplication::builder()
///         .with_config(Config::from_str(toml).unwrap())
///         .banner(Banner::off())
///         .output(std::io::sink())
///         .listener(seen)
///         .auto_configuration::<CacheAutoConfiguration>()
///         .run()
/// };
///
/// let seen = Seen::default();
/// run("[cache]\nttl = \"1m\"", seen.clone()).await?;
/// assert!(*seen.0.lock().unwrap());
///
/// let err = run("[cache]\ntype = \"disk\"", Seen::default()).await.unwrap_err();
/// let report = err.analysis().ok_or("no report")?.to_string();
/// assert!(report.contains("`cache.type`"));
///
/// assert!(CacheAutoConfiguration::properties().iter().any(|p| p.key == "cache.ttl"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[component]
pub struct CacheAutoConfiguration;

impl Configuration for CacheAutoConfiguration {
    fn register(builder: ContainerBuilder) -> ContainerBuilder {
        builder
            .try_bean(cache_settings)
            .try_bean(cache_store)
            .provides(|s: Arc<ConfiguredStore>| -> Arc<dyn CacheStore> { s })
            .on_missing_bean::<dyn CacheStore>()
            .bean(|store: Arc<dyn CacheStore>, settings: Arc<CacheSettings>| {
                CacheManager::new(store, &settings)
            })
            .on_missing_bean::<CacheManager>()
    }
}

impl AutoConfiguration for CacheAutoConfiguration {
    /// Runs when the configuration has a `cache` section.
    fn conditions() -> Conditions {
        Conditions::new().on_property("cache")
    }

    /// The Redis store takes the `RedisConnection` bean.
    fn after() -> Vec<ConfigRef> {
        [
            #[cfg(feature = "cache-redis")]
            ConfigRef::of::<super::RedisAutoConfiguration>(),
        ]
        .into()
    }

    fn properties() -> &'static [PropertyMetadata] {
        static CACHE: OnceLock<Vec<PropertyMetadata>> = OnceLock::new();
        CACHE.get_or_init(|| {
            oxbloom_cache::PROPERTIES
                .iter()
                .map(|&(key, ty, default, text)| PropertyMetadata::new(key, ty, default, text))
                .collect()
        })
    }
}

/// The settings of the `cache` keys; the `ConfigError` stays the typed source.
fn cache_settings(config: Arc<Config>) -> Result<CacheSettings, DiError> {
    CacheSettings::from_config(&config).map_err(DiError::creation_from::<CacheSettings>)
}

/// The store of `cache.type`.
fn cache_store(
    settings: Arc<CacheSettings>,
    #[cfg(feature = "cache-redis")] connection: Option<Arc<RedisConnection>>,
) -> Result<ConfiguredStore, DiError> {
    let store: Arc<dyn CacheStore> = match settings.kind {
        CacheType::Memory => Arc::new(memory_store(&settings)),
        CacheType::None => Arc::new(NoopStore),
        CacheType::Redis => {
            #[cfg(feature = "cache-redis")]
            let store = redis_store(&settings, connection.as_deref());
            #[cfg(not(feature = "cache-redis"))]
            let store = redis_store();
            store.map_err(DiError::creation_from::<ConfiguredStore>)?
        }
    };
    Ok(ConfiguredStore(store))
}

fn memory_store(settings: &CacheSettings) -> MemoryStore {
    settings.caches.iter().fold(
        MemoryStore::new(settings.max_entries),
        |store, (name, cache)| match cache.max_entries {
            Some(max) => store.with_max_entries(name, max),
            None => store,
        },
    )
}

#[cfg(feature = "cache-redis")]
fn redis_store(
    settings: &CacheSettings,
    connection: Option<&RedisConnection>,
) -> Result<Arc<dyn CacheStore>, ConfigError> {
    let connection = connection.ok_or_else(|| {
        ConfigError::invalid(
            "cache.type",
            "`redis` needs a `redis` table and `RedisAutoConfiguration`",
        )
    })?;
    Ok(Arc::new(oxbloom_cache::RedisStore::new(
        connection.clone(),
        &settings.redis_key_prefix,
    )))
}

#[cfg(not(feature = "cache-redis"))]
fn redis_store() -> Result<Arc<dyn CacheStore>, ConfigError> {
    Err(ConfigError::invalid(
        "cache.type",
        "`redis` needs the `cache-redis` feature of `oxbloom-boot`",
    ))
}

/// The store built from the settings; it only hands every call to that store, so the container
/// can provide it as `dyn CacheStore`. Its `Debug` shows nothing.
struct ConfiguredStore(Arc<dyn CacheStore>);

impl fmt::Debug for ConfiguredStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ConfiguredStore")
    }
}

#[async_trait]
impl CacheStore for ConfiguredStore {
    async fn get(&self, cache: &str, key: &str) -> Result<Option<Vec<u8>>, CacheError> {
        self.0.get(cache, key).await
    }

    async fn put(
        &self,
        cache: &str,
        key: &str,
        value: Vec<u8>,
        ttl: Duration,
    ) -> Result<(), CacheError> {
        self.0.put(cache, key, value, ttl).await
    }

    async fn remove(&self, cache: &str, key: &str) -> Result<(), CacheError> {
        self.0.remove(cache, key).await
    }

    async fn clear(&self, cache: &str) -> Result<(), CacheError> {
        self.0.clear(cache).await
    }
}
