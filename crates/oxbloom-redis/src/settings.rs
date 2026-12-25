//! Reads the `redis.*` keys into a [`RedisSettings`] and validates them.
//!
//! The URL is a secret. It is not read here: [`RedisClient::build`](crate::RedisClient::build)
//! parses it, and no error or `Debug` output contains any part of it.

use std::time::Duration;

use oxbloom_config::{Config, ConfigError, Secret};
use serde::Deserialize;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_SESSION_KEY_PREFIX: &str = "oxbloom:session:";

/// The settings of the Redis connection, from the `redis.*` keys.
///
/// The `Debug` output redacts the URL. Build it with [`RedisSettings::from_config`].
///
/// # Examples
///
/// ```
/// use oxbloom_config::Config;
/// use oxbloom_redis::RedisSettings;
///
/// let config = Config::from_str("[redis]\nurl = \"redis://app:hunter2@cache/0\"")?;
/// let settings = RedisSettings::from_config(&config)?;
/// assert!(!format!("{settings:?}").contains("hunter2"));
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Debug, Clone)]
pub struct RedisSettings {
    /// The connection URL, `redis://` or `rediss://`, with optional user, password and
    /// database number. A secret, never shown by `Debug`.
    pub url: Secret<String>,
    /// The name of the SSL bundle with the trust roots or client certificate. It needs a
    /// `rediss://` URL. The caller resolves the name.
    pub ssl_bundle: Option<String>,
    /// The limit of one connection attempt. Default 5 seconds.
    pub connect_timeout: Duration,
    /// The limit of each command, connecting included. Default 2 seconds.
    pub command_timeout: Duration,
    /// Whether the application connects while it starts. Default true.
    pub connect_on_startup: bool,
    /// Put before the session id to form the key of a session. Default `oxbloom:session:`.
    pub session_key_prefix: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawRedis {
    url: Option<Secret<String>>,
    ssl_bundle: Option<String>,
    connect_timeout: Option<Duration>,
    command_timeout: Option<Duration>,
    connect_on_startup: Option<bool>,
    session: RawSession,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawSession {
    key_prefix: Option<String>,
}

fn timeout(value: Option<Duration>, key: &str, default: Duration) -> Result<Duration, ConfigError> {
    match value {
        Some(Duration::ZERO) => Err(ConfigError::invalid(key, "must be longer than zero")),
        value => Ok(value.unwrap_or(default)),
    }
}

impl RedisSettings {
    /// Reads the settings from the `redis` section of `config`.
    ///
    /// # Errors
    ///
    /// Fails with a [`ConfigError`] naming the full key, and never the URL, for a missing
    /// `redis.url`, an unknown key, a value of the wrong type, a bad or zero duration and an
    /// empty `ssl-bundle`. The URL itself is checked by
    /// [`RedisClient::build`](crate::RedisClient::build).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use oxbloom_config::Config;
    /// use oxbloom_redis::RedisSettings;
    ///
    /// let config = Config::from_str("[redis]\nurl = \"redis://cache\"\ncommand-timeout = \"1s\"")?;
    /// let settings = RedisSettings::from_config(&config)?;
    /// assert_eq!(settings.command_timeout, Duration::from_secs(1));
    ///
    /// let err = RedisSettings::from_config(&Config::from_str("")?).unwrap_err();
    /// assert!(err.to_string().contains("redis.url"));
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn from_config(config: &Config) -> Result<Self, ConfigError> {
        let raw = match config.get::<RawRedis>("redis") {
            Ok(raw) => raw,
            Err(ConfigError::Missing { .. }) => RawRedis::default(),
            Err(e) => return Err(e),
        };
        let Some(url) = raw.url else {
            return Err(ConfigError::invalid("redis.url", "is required"));
        };
        if raw.ssl_bundle.as_deref() == Some("") {
            return Err(ConfigError::invalid(
                "redis.ssl-bundle",
                "must not be empty",
            ));
        }
        Ok(Self {
            url,
            ssl_bundle: raw.ssl_bundle,
            connect_timeout: timeout(
                raw.connect_timeout,
                "redis.connect-timeout",
                DEFAULT_CONNECT_TIMEOUT,
            )?,
            command_timeout: timeout(
                raw.command_timeout,
                "redis.command-timeout",
                DEFAULT_COMMAND_TIMEOUT,
            )?,
            connect_on_startup: raw.connect_on_startup.unwrap_or(true),
            session_key_prefix: raw
                .session
                .key_prefix
                .unwrap_or_else(|| DEFAULT_SESSION_KEY_PREFIX.to_string()),
        })
    }
}

/// The property metadata of every `redis.*` key: `(key, type, default, description)`, in the
/// shape of `oxbloom_ssl::PROPERTIES`.
///
/// # Examples
///
/// ```
/// use oxbloom_redis::PROPERTIES;
///
/// let (_, ty, default, _) = PROPERTIES.iter().find(|p| p.0 == "redis.command-timeout").unwrap();
/// assert_eq!((*ty, *default), ("Duration", Some("2s")));
/// ```
pub const PROPERTIES: &[(&str, &str, Option<&str>, &str)] = &[
    (
        "redis.url",
        "String (secret)",
        None,
        "The connection URL, `redis://` or `rediss://`, with optional user, password and database number.",
    ),
    (
        "redis.ssl-bundle",
        "String",
        None,
        "The SSL bundle with the trust roots or client certificate; needs `rediss://`.",
    ),
    (
        "redis.connect-timeout",
        "Duration",
        Some("5s"),
        "The limit of one connection attempt.",
    ),
    (
        "redis.command-timeout",
        "Duration",
        Some("2s"),
        "The limit of each command, connecting included.",
    ),
    (
        "redis.connect-on-startup",
        "bool",
        Some("true"),
        "Whether the application connects while it starts.",
    ),
    (
        "redis.session.key-prefix",
        "String",
        Some("oxbloom:session:"),
        "Put before the session id to form the key of a session.",
    ),
];
