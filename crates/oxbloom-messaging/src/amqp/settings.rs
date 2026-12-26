//! Reads the `amqp.*` keys into an [`AmqpSettings`] and validates them.
//!
//! The URL is a secret. It is not parsed here: connecting parses it, and no error or `Debug`
//! output contains any part of it.

use std::time::Duration;

use oxbloom_config::{Config, ConfigError, Secret};
use serde::Deserialize;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_PUBLISH_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_HEARTBEAT: Duration = Duration::from_secs(30);
const DEFAULT_PREFETCH: u16 = 10;
const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_RETRY_DELAYS: [u64; 4] = [10, 60, 600, 3600];

/// The settings of AMQP, from the `amqp.*` keys.
///
/// The `Debug` output redacts the URL. Build it with [`AmqpSettings::from_config`].
///
/// # Examples
///
/// ```
/// use oxbloom_config::Config;
/// use oxbloom_messaging::amqp::AmqpSettings;
///
/// let config = Config::from_str("[amqp]\nurl = \"amqp://app:hunter2@broker\"")?;
/// let settings = AmqpSettings::from_config(&config)?;
/// assert!(!format!("{settings:?}").contains("hunter2"));
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Debug, Clone)]
pub struct AmqpSettings {
    /// The broker URL, `amqp://` or `amqps://`, with optional user, password and virtual
    /// host. A secret, never shown by `Debug`.
    pub url: Secret<String>,
    /// The name of the SSL bundle with the trust roots or client certificate. It needs an
    /// `amqps://` URL. The caller resolves the name.
    pub ssl_bundle: Option<String>,
    /// The limit of one connection attempt. Default 5 seconds.
    pub connect_timeout: Duration,
    /// The limit of a whole publish. Default 5 seconds.
    pub publish_timeout: Duration,
    /// The AMQP heartbeat, 1 to 65535 seconds; a fraction of a second is dropped. Default 30
    /// seconds.
    pub heartbeat: Duration,
    /// Whether an unreachable broker fails the startup. Default true.
    pub connect_on_startup: bool,
    /// The unacknowledged messages per consumer, at least 1. Default 10.
    pub prefetch: u16,
    /// How long shutdown waits for running handlers. Default 20 seconds.
    pub shutdown_timeout: Duration,
    /// Whether queues, exchanges and bindings are declared. Default true.
    pub declare: bool,
    /// The waits before the retries of a failed job, from `amqp.jobs.retry-delays`: the n-th
    /// failed attempt waits the n-th value, and the last value repeats. Never empty; each
    /// value is 1 to 4294967295 milliseconds. Default 10 s, 1 min, 10 min and 1 h.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::amqp::AmqpSettings;
    ///
    /// let config = Config::from_str(
    ///     "[amqp]\nurl = \"amqp://broker\"\n[amqp.jobs]\nretry-delays = [\"5s\", \"1m\"]",
    /// )?;
    /// let delays = AmqpSettings::from_config(&config)?.retry_delays;
    /// assert_eq!(delays, [Duration::from_secs(5), Duration::from_secs(60)]);
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub retry_delays: Vec<Duration>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawAmqp {
    url: Option<Secret<String>>,
    ssl_bundle: Option<String>,
    connect_timeout: Option<Duration>,
    publish_timeout: Option<Duration>,
    heartbeat: Option<Duration>,
    connect_on_startup: Option<bool>,
    prefetch: Option<u16>,
    shutdown_timeout: Option<Duration>,
    declare: Option<bool>,
    jobs: Option<RawJobs>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawJobs {
    retry_delays: Option<Vec<Duration>>,
}

fn timeout(value: Option<Duration>, key: &str, default: Duration) -> Result<Duration, ConfigError> {
    match value {
        Some(Duration::ZERO) => Err(ConfigError::invalid(key, "must be longer than zero")),
        value => Ok(value.unwrap_or(default)),
    }
}

fn retry_delays(value: Option<Vec<Duration>>) -> Result<Vec<Duration>, ConfigError> {
    let delays = value.unwrap_or_else(|| DEFAULT_RETRY_DELAYS.map(Duration::from_secs).to_vec());
    // A wait queue's `x-message-ttl` counts whole milliseconds in 32 bits.
    let range = Duration::from_millis(1)..=Duration::from_millis(u32::MAX.into());
    if delays.is_empty() || !delays.iter().all(|delay| range.contains(delay)) {
        return Err(ConfigError::invalid(
            "amqp.jobs.retry-delays",
            "must be a non-empty list of delays of 1ms to 4294967295ms each",
        ));
    }
    Ok(delays)
}

impl AmqpSettings {
    /// Reads the settings from the `amqp` section of `config`.
    ///
    /// # Errors
    ///
    /// Fails with a [`ConfigError`] naming the full key, and never the URL, for a missing
    /// `amqp.url`, an unknown key, a value of the wrong type, a bad or zero duration, a
    /// heartbeat outside 1 to 65535 seconds, a zero prefetch, an empty `ssl-bundle`, and an
    /// empty `jobs.retry-delays` or one with a delay outside 1 to 4294967295 milliseconds.
    /// The URL itself is checked when connecting.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::amqp::AmqpSettings;
    ///
    /// let config = Config::from_str("[amqp]\nurl = \"amqp://broker\"\nprefetch = 50")?;
    /// assert_eq!(AmqpSettings::from_config(&config)?.prefetch, 50);
    ///
    /// let err = AmqpSettings::from_config(&Config::from_str("")?).unwrap_err();
    /// assert!(err.to_string().contains("amqp.url"));
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn from_config(config: &Config) -> Result<Self, ConfigError> {
        let raw = match config.get::<RawAmqp>("amqp") {
            Ok(raw) => raw,
            Err(ConfigError::Missing { .. }) => RawAmqp::default(),
            Err(e) => return Err(e),
        };
        let Some(url) = raw.url else {
            return Err(ConfigError::invalid("amqp.url", "is required"));
        };
        if raw.ssl_bundle.as_deref() == Some("") {
            return Err(ConfigError::invalid("amqp.ssl-bundle", "must not be empty"));
        }
        let heartbeat = raw.heartbeat.unwrap_or(DEFAULT_HEARTBEAT);
        if !(1..=u64::from(u16::MAX)).contains(&heartbeat.as_secs()) {
            return Err(ConfigError::invalid(
                "amqp.heartbeat",
                "must be 1 to 65535 seconds",
            ));
        }
        let prefetch = raw.prefetch.unwrap_or(DEFAULT_PREFETCH);
        if prefetch == 0 {
            return Err(ConfigError::invalid("amqp.prefetch", "must be at least 1"));
        }
        Ok(Self {
            url,
            ssl_bundle: raw.ssl_bundle,
            connect_timeout: timeout(
                raw.connect_timeout,
                "amqp.connect-timeout",
                DEFAULT_CONNECT_TIMEOUT,
            )?,
            publish_timeout: timeout(
                raw.publish_timeout,
                "amqp.publish-timeout",
                DEFAULT_PUBLISH_TIMEOUT,
            )?,
            heartbeat,
            connect_on_startup: raw.connect_on_startup.unwrap_or(true),
            prefetch,
            shutdown_timeout: timeout(
                raw.shutdown_timeout,
                "amqp.shutdown-timeout",
                DEFAULT_SHUTDOWN_TIMEOUT,
            )?,
            declare: raw.declare.unwrap_or(true),
            retry_delays: retry_delays(raw.jobs.unwrap_or_default().retry_delays)?,
        })
    }
}

/// The property metadata of every `amqp.*` key: `(key, type, default, description)`, in the
/// shape of `oxbloom_ssl::PROPERTIES`.
///
/// # Examples
///
/// ```
/// use oxbloom_messaging::amqp::PROPERTIES;
///
/// let (_, ty, default, _) = PROPERTIES.iter().find(|p| p.0 == "amqp.prefetch").unwrap();
/// assert_eq!((*ty, *default), ("u16", Some("10")));
/// ```
pub const PROPERTIES: &[(&str, &str, Option<&str>, &str)] = &[
    (
        "amqp.url",
        "String (secret)",
        None,
        "The broker URL, `amqp://` or `amqps://`, with optional user, password and virtual host.",
    ),
    (
        "amqp.ssl-bundle",
        "String",
        None,
        "The SSL bundle with the trust roots or client certificate; needs `amqps://`.",
    ),
    (
        "amqp.connect-timeout",
        "Duration",
        Some("5s"),
        "The limit of one connection attempt: TCP, TLS and the AMQP handshake.",
    ),
    (
        "amqp.publish-timeout",
        "Duration",
        Some("5s"),
        "The limit of a whole publish, the confirmation of the broker included.",
    ),
    (
        "amqp.heartbeat",
        "Duration",
        Some("30s"),
        "The AMQP heartbeat, in whole seconds.",
    ),
    (
        "amqp.connect-on-startup",
        "bool",
        Some("true"),
        "Whether an unreachable broker fails the startup.",
    ),
    (
        "amqp.prefetch",
        "u16",
        Some("10"),
        "The unacknowledged messages per consumer.",
    ),
    (
        "amqp.shutdown-timeout",
        "Duration",
        Some("20s"),
        "How long shutdown waits for running handlers. The application's shutdown deadline is \
         shared with every other service, so keep it well below that.",
    ),
    (
        "amqp.declare",
        "bool",
        Some("true"),
        "Whether queues, exchanges and bindings are declared.",
    ),
    (
        "amqp.jobs.retry-delays",
        "Vec<Duration>",
        Some("10s, 1m, 10m, 1h"),
        "The waits before the retries of a failed job; the last one repeats.",
    ),
];
