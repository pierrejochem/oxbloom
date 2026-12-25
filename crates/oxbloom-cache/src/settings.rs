//! Reads the `cache.*` keys into a [`CacheSettings`] and validates them.

use std::collections::BTreeMap;
use std::time::Duration;

use oxbloom_config::{Config, ConfigError};
use serde::Deserialize;

use crate::manager::is_valid_name;

const DEFAULT_TTL: Duration = Duration::from_secs(600);
const MIN_TTL: Duration = Duration::from_millis(1);
const DEFAULT_MAX_ENTRIES: u64 = 10_000;
const DEFAULT_REDIS_KEY_PREFIX: &str = "oxbloom:cache:";

/// Where the entries are kept, the key `cache.type`.
///
/// # Examples
///
/// ```
/// use oxbloom_cache::{CacheSettings, CacheType};
/// use oxbloom_config::Config;
///
/// let config = Config::from_str("[cache]\ntype = \"none\"")?;
/// assert_eq!(CacheSettings::from_config(&config)?.kind, CacheType::None);
/// assert_eq!(CacheType::default(), CacheType::Memory);
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum CacheType {
    /// `memory`: in this process.
    #[default]
    Memory,
    /// `redis`: on a Redis server.
    Redis,
    /// `none`: every lookup misses and nothing is stored.
    None,
}

/// The settings of one cache that differ, the keys `cache.caches.<name>.*`.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use oxbloom_cache::CacheSettings;
/// use oxbloom_config::Config;
///
/// let config = Config::from_str("[cache.caches.users]\nttl = \"1m\"")?;
/// let users = CacheSettings::from_config(&config)?.caches["users"];
/// assert_eq!(users.ttl, Some(Duration::from_secs(60)));
/// assert_eq!(users.max_entries, None);
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheOverride {
    /// The time to live of an entry of this cache.
    pub ttl: Option<Duration>,
    /// The most entries of this cache, memory only.
    pub max_entries: Option<u64>,
}

/// The settings of the caches, from the `cache.*` keys.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use oxbloom_cache::{CacheSettings, CacheType};
///
/// let settings = CacheSettings::default();
/// assert_eq!(settings.kind, CacheType::Memory);
/// assert_eq!(settings.ttl, Duration::from_secs(600));
/// assert_eq!(settings.max_entries, 10_000);
/// assert_eq!(settings.redis_key_prefix, "oxbloom:cache:");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheSettings {
    /// `cache.type`. Default `memory`.
    pub kind: CacheType,
    /// The time to live of an entry, at least 1ms. Default 10 minutes.
    pub ttl: Duration,
    /// The most entries of each cache, memory only. Default 10000.
    pub max_entries: u64,
    /// The caches with settings of their own, by name.
    pub caches: BTreeMap<String, CacheOverride>,
    /// Put before the cache name to form a Redis key. Default `oxbloom:cache:`.
    pub redis_key_prefix: String,
}

impl Default for CacheSettings {
    fn default() -> Self {
        Self {
            kind: CacheType::default(),
            ttl: DEFAULT_TTL,
            max_entries: DEFAULT_MAX_ENTRIES,
            caches: BTreeMap::new(),
            redis_key_prefix: DEFAULT_REDIS_KEY_PREFIX.to_string(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawCache {
    #[serde(rename = "type")]
    kind: Option<String>,
    ttl: Option<Duration>,
    max_entries: Option<u64>,
    caches: BTreeMap<String, RawOverride>,
    redis: RawRedis,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawOverride {
    ttl: Option<Duration>,
    max_entries: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawRedis {
    key_prefix: Option<String>,
}

fn check_ttl(ttl: Option<Duration>, prefix: &str) -> Result<Option<Duration>, ConfigError> {
    if ttl.is_some_and(|ttl| ttl < MIN_TTL) {
        return Err(ConfigError::invalid(
            format!("{prefix}.ttl"),
            "must be at least 1ms",
        ));
    }
    Ok(ttl)
}

fn check_max_entries(max: Option<u64>, prefix: &str) -> Result<Option<u64>, ConfigError> {
    if max == Some(0) {
        return Err(ConfigError::invalid(
            format!("{prefix}.max-entries"),
            "must be at least 1; `cache.type = \"none\"` turns caching off",
        ));
    }
    Ok(max)
}

impl CacheSettings {
    /// Reads the settings from the `cache` section of `config`. A missing section gives the
    /// defaults.
    ///
    /// # Errors
    ///
    /// Fails with a [`ConfigError`] naming the key, and never the value, for an unknown key, a
    /// value of the wrong type, a `type` other than `memory`, `redis` and `none`, a `ttl`
    /// below 1ms, a `max-entries` of zero and a cache name that
    /// [`CacheManager::cache`](crate::CacheManager::cache) refuses.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_cache::CacheSettings;
    /// use oxbloom_config::Config;
    ///
    /// let config = Config::from_str("[cache]\nmax-entries = 50")?;
    /// assert_eq!(CacheSettings::from_config(&config)?.max_entries, 50);
    ///
    /// let config = Config::from_str("[cache]\nttl = \"0s\"")?;
    /// let err = CacheSettings::from_config(&config).unwrap_err();
    /// assert!(err.to_string().contains("cache.ttl"));
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn from_config(config: &Config) -> Result<Self, ConfigError> {
        let raw = match config.get::<RawCache>("cache") {
            Ok(raw) => raw,
            Err(ConfigError::Missing { .. }) => RawCache::default(),
            Err(e) => return Err(e),
        };
        let kind = match raw.kind.as_deref() {
            None | Some("memory") => CacheType::Memory,
            Some("redis") => CacheType::Redis,
            Some("none") => CacheType::None,
            Some(_) => {
                return Err(ConfigError::invalid(
                    "cache.type",
                    "must be `memory`, `redis` or `none`",
                ));
            }
        };
        let mut caches = BTreeMap::new();
        for (name, cache) in raw.caches {
            let key = format!("cache.caches.{name}");
            if !is_valid_name(&name) {
                return Err(ConfigError::invalid(
                    key,
                    "a cache name holds only ASCII letters, digits, `_`, `.` and `-`",
                ));
            }
            let cache = CacheOverride {
                ttl: check_ttl(cache.ttl, &key)?,
                max_entries: check_max_entries(cache.max_entries, &key)?,
            };
            caches.insert(name, cache);
        }
        Ok(Self {
            kind,
            ttl: check_ttl(raw.ttl, "cache")?.unwrap_or(DEFAULT_TTL),
            max_entries: check_max_entries(raw.max_entries, "cache")?
                .unwrap_or(DEFAULT_MAX_ENTRIES),
            caches,
            redis_key_prefix: raw
                .redis
                .key_prefix
                .unwrap_or_else(|| DEFAULT_REDIS_KEY_PREFIX.to_string()),
        })
    }
}

/// The property metadata of every `cache.*` key: `(key, type, default, description)`, in the
/// shape of `oxbloom_ssl::PROPERTIES`.
///
/// # Examples
///
/// ```
/// use oxbloom_cache::PROPERTIES;
///
/// let (_, ty, default, _) = PROPERTIES.iter().find(|p| p.0 == "cache.ttl").unwrap();
/// assert_eq!((*ty, *default), ("Duration", Some("10m")));
/// ```
pub const PROPERTIES: &[(&str, &str, Option<&str>, &str)] = &[
    (
        "cache.type",
        "String",
        Some("memory"),
        "`memory`, `redis` or `none` (every lookup misses, nothing is stored).",
    ),
    (
        "cache.ttl",
        "Duration",
        Some("10m"),
        "The time to live of an entry; at least 1ms.",
    ),
    (
        "cache.max-entries",
        "u64",
        Some("10000"),
        "The most entries of each cache, memory only; at least 1.",
    ),
    (
        "cache.caches.<name>.ttl",
        "Duration",
        None,
        "The time to live of an entry of one cache; unset uses `cache.ttl`.",
    ),
    (
        "cache.caches.<name>.max-entries",
        "u64",
        None,
        "The most entries of one cache, memory only; unset uses `cache.max-entries`.",
    ),
    (
        "cache.redis.key-prefix",
        "String",
        Some("oxbloom:cache:"),
        "The Redis key is this prefix, the cache name, `:` and the serialized key.",
    ),
];
