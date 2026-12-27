//! Reads the `kafka.*` keys into a [`KafkaSettings`] and validates them.

use std::time::Duration;

use oxbloom_config::{Config, ConfigError, Secret};
use serde::Deserialize;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_PUBLISH_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_RETRY_ATTEMPTS: u32 = 3;
const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(1);

/// The settings of Kafka, from the `kafka.*` keys.
///
/// The `Debug` output redacts the SASL password. Build it with
/// [`KafkaSettings::from_config`].
///
/// # Examples
///
/// ```
/// use oxbloom_config::Config;
/// use oxbloom_messaging::kafka::KafkaSettings;
///
/// let config = Config::from_str("[kafka]\nbootstrap-servers = \"a:9092,b:9092\"")?;
/// let settings = KafkaSettings::from_config(&config)?;
/// assert_eq!(settings.bootstrap_servers, "a:9092,b:9092");
/// assert_eq!(settings.retry_attempts, 3);
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Debug, Clone)]
pub struct KafkaSettings {
    /// The first brokers to ask, as `host:port`, comma separated.
    pub bootstrap_servers: String,
    /// The consumer group of all listeners. Required with listeners.
    pub group_id: Option<String>,
    /// Whether connections are encrypted, and the broker's certificate and host name are
    /// checked. Default false.
    pub tls: bool,
    /// The name of the SSL bundle with the trust roots or client certificate. It needs
    /// `tls`. The caller resolves the name.
    pub ssl_bundle: Option<String>,
    /// The SASL authentication, if any.
    pub sasl: Option<SaslSettings>,
    /// The limit of the connection check. Default 5 seconds.
    pub connect_timeout: Duration,
    /// The limit of a whole publish. Default 5 seconds.
    pub publish_timeout: Duration,
    /// Whether an unreachable cluster fails the startup. Default true.
    pub connect_on_startup: bool,
    /// How long shutdown waits for running handlers. Default 20 seconds.
    pub shutdown_timeout: Duration,
    /// Whether missing topics are created. Default true.
    pub declare: bool,
    /// How often a record runs before it goes to the dead-letter topic, at least 1, from
    /// `kafka.retry.attempts`. Default 3.
    pub retry_attempts: u32,
    /// The pause between two runs of a record, from `kafka.retry.delay`. Default 1 second.
    pub retry_delay: Duration,
}

/// The SASL authentication, from the `kafka.sasl.*` keys.
///
/// # Examples
///
/// ```
/// use oxbloom_config::Config;
/// use oxbloom_messaging::kafka::{KafkaSettings, SaslMechanism};
///
/// let config = Config::from_str(
///     "[kafka]\nbootstrap-servers = \"a:9092\"\ntls = true\n\
///      [kafka.sasl]\nmechanism = \"plain\"\nusername = \"app\"\npassword = \"hunter2\"",
/// )?;
/// let sasl = KafkaSettings::from_config(&config)?.sasl.expect("configured");
/// assert_eq!(sasl.mechanism, SaslMechanism::Plain);
/// assert!(!format!("{sasl:?}").contains("hunter2"));
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Debug, Clone)]
pub struct SaslSettings {
    /// How the password is checked.
    pub mechanism: SaslMechanism,
    /// The user name.
    pub username: String,
    /// The password. A secret, never shown by `Debug`.
    pub password: Secret<String>,
}

/// A SASL mechanism, the value of `kafka.sasl.mechanism`.
///
/// # Examples
///
/// ```
/// use oxbloom_config::Config;
/// use oxbloom_messaging::kafka::{KafkaSettings, SaslMechanism};
///
/// let config = Config::from_str(
///     "[kafka]\nbootstrap-servers = \"a:9092\"\n\
///      [kafka.sasl]\nmechanism = \"scram-sha-256\"\nusername = \"app\"\npassword = \"pw\"",
/// )?;
/// let sasl = KafkaSettings::from_config(&config)?.sasl.expect("configured");
/// assert_eq!(sasl.mechanism, SaslMechanism::ScramSha256);
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaslMechanism {
    /// `plain`: the password itself is sent, so use it with `tls`.
    Plain,
    /// `scram-sha-256`.
    ScramSha256,
    /// `scram-sha-512`.
    ScramSha512,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawKafka {
    bootstrap_servers: Option<String>,
    group_id: Option<String>,
    tls: Option<bool>,
    ssl_bundle: Option<String>,
    sasl: Option<RawSasl>,
    connect_timeout: Option<Duration>,
    publish_timeout: Option<Duration>,
    connect_on_startup: Option<bool>,
    shutdown_timeout: Option<Duration>,
    declare: Option<bool>,
    retry: Option<RawRetry>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawSasl {
    mechanism: Option<String>,
    username: Option<String>,
    password: Option<Secret<String>>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawRetry {
    attempts: Option<u32>,
    delay: Option<Duration>,
}

fn timeout(value: Option<Duration>, key: &str, default: Duration) -> Result<Duration, ConfigError> {
    match value {
        Some(Duration::ZERO) => Err(ConfigError::invalid(key, "must be longer than zero")),
        value => Ok(value.unwrap_or(default)),
    }
}

/// `error`, with the key of an unknown field added to the table it was found in.
fn name_unknown_key(error: ConfigError) -> ConfigError {
    if let ConfigError::Invalid { key, message, .. } = &error
        && let Some(rest) = message.strip_prefix("unknown field `")
        && let Some((field, _)) = rest.split_once('`')
    {
        return ConfigError::invalid(format!("{key}.{}", field.replace('_', "-")), "unknown key");
    }
    error
}

/// `value`, which must be present and not blank.
fn required(value: Option<String>, key: &str) -> Result<String, ConfigError> {
    match value {
        None => Err(ConfigError::invalid(key, "is required")),
        Some(value) if value.trim().is_empty() => {
            Err(ConfigError::invalid(key, "must not be empty"))
        }
        Some(value) => Ok(value),
    }
}

/// `value`, which may be absent but not blank.
fn optional(value: Option<String>, key: &str) -> Result<Option<String>, ConfigError> {
    value.map(|value| required(Some(value), key)).transpose()
}

fn sasl(raw: RawSasl) -> Result<SaslSettings, ConfigError> {
    // The message never repeats the value.
    let mechanism = match raw.mechanism.as_deref() {
        Some("plain") => SaslMechanism::Plain,
        Some("scram-sha-256") => SaslMechanism::ScramSha256,
        Some("scram-sha-512") => SaslMechanism::ScramSha512,
        _ => {
            return Err(ConfigError::invalid(
                "kafka.sasl.mechanism",
                "must be `plain`, `scram-sha-256` or `scram-sha-512`",
            ));
        }
    };
    let username = required(raw.username, "kafka.sasl.username")?;
    let password = match raw.password {
        Some(password) if !password.expose().is_empty() => password,
        _ => {
            return Err(ConfigError::invalid(
                "kafka.sasl.password",
                "is required and must not be empty",
            ));
        }
    };
    Ok(SaslSettings {
        mechanism,
        username,
        password,
    })
}

impl KafkaSettings {
    /// Reads the settings from the `kafka` section of `config`.
    ///
    /// SASL without `tls` is accepted and logs a warning.
    ///
    /// # Errors
    ///
    /// Fails with a [`ConfigError`] naming the full key, and never a secret, for a missing or
    /// empty `kafka.bootstrap-servers`, an unknown key, a value of the wrong type, an empty
    /// `group-id` or `ssl-bundle`, an `ssl-bundle` without `tls`, a `sasl` table without a
    /// known mechanism, a user name and a password, a bad or zero timeout and a zero
    /// `retry.attempts`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::kafka::KafkaSettings;
    ///
    /// let err = KafkaSettings::from_config(&Config::from_str("")?).unwrap_err();
    /// assert!(err.to_string().contains("kafka.bootstrap-servers"));
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn from_config(config: &Config) -> Result<Self, ConfigError> {
        let raw = match config.get::<RawKafka>("kafka") {
            Ok(raw) => raw,
            Err(ConfigError::Missing { .. }) => RawKafka::default(),
            Err(e) => return Err(name_unknown_key(e)),
        };
        let bootstrap_servers = required(raw.bootstrap_servers, "kafka.bootstrap-servers")?;
        let group_id = optional(raw.group_id, "kafka.group-id")?;
        let tls = raw.tls.unwrap_or(false);
        let ssl_bundle = optional(raw.ssl_bundle, "kafka.ssl-bundle")?;
        if ssl_bundle.is_some() && !tls {
            return Err(ConfigError::invalid(
                "kafka.ssl-bundle",
                "needs `kafka.tls = true`",
            ));
        }
        let sasl = raw.sasl.map(sasl).transpose()?;
        let retry = raw.retry.unwrap_or_default();
        let retry_attempts = retry.attempts.unwrap_or(DEFAULT_RETRY_ATTEMPTS);
        if retry_attempts == 0 {
            return Err(ConfigError::invalid(
                "kafka.retry.attempts",
                "must be at least 1",
            ));
        }
        let settings = Self {
            bootstrap_servers,
            group_id,
            tls,
            ssl_bundle,
            sasl,
            connect_timeout: timeout(
                raw.connect_timeout,
                "kafka.connect-timeout",
                DEFAULT_CONNECT_TIMEOUT,
            )?,
            publish_timeout: timeout(
                raw.publish_timeout,
                "kafka.publish-timeout",
                DEFAULT_PUBLISH_TIMEOUT,
            )?,
            connect_on_startup: raw.connect_on_startup.unwrap_or(true),
            shutdown_timeout: timeout(
                raw.shutdown_timeout,
                "kafka.shutdown-timeout",
                DEFAULT_SHUTDOWN_TIMEOUT,
            )?,
            declare: raw.declare.unwrap_or(true),
            retry_attempts,
            retry_delay: retry.delay.unwrap_or(DEFAULT_RETRY_DELAY),
        };
        if settings.sasl.is_some() && !settings.tls {
            tracing::warn!(
                target: "oxbloom::kafka",
                "`kafka.sasl` without `kafka.tls`: the connection is not encrypted"
            );
        }
        Ok(settings)
    }
}

/// The property metadata of every `kafka.*` key: `(key, type, default, description)`, in the
/// shape of `oxbloom_ssl::PROPERTIES`.
///
/// # Examples
///
/// ```
/// use oxbloom_messaging::kafka::PROPERTIES;
///
/// let (_, ty, default, _) = PROPERTIES.iter().find(|p| p.0 == "kafka.retry.attempts").unwrap();
/// assert_eq!((*ty, *default), ("u32", Some("3")));
/// ```
pub const PROPERTIES: &[(&str, &str, Option<&str>, &str)] = &[
    (
        "kafka.bootstrap-servers",
        "String",
        None,
        "The first brokers to ask, as `host:port`, comma separated.",
    ),
    (
        "kafka.group-id",
        "String",
        None,
        "The consumer group of all listeners; required with listeners.",
    ),
    (
        "kafka.tls",
        "bool",
        Some("false"),
        "Whether connections are encrypted and the broker's certificate and host name checked.",
    ),
    (
        "kafka.ssl-bundle",
        "String",
        None,
        "The SSL bundle with the trust roots or client certificate; needs `kafka.tls`.",
    ),
    (
        "kafka.sasl.mechanism",
        "String",
        None,
        "The SASL mechanism: `plain`, `scram-sha-256` or `scram-sha-512`.",
    ),
    (
        "kafka.sasl.username",
        "String",
        None,
        "The SASL user name; required with a mechanism.",
    ),
    (
        "kafka.sasl.password",
        "String (secret)",
        None,
        "The SASL password; required with a mechanism.",
    ),
    (
        "kafka.connect-timeout",
        "Duration",
        Some("5s"),
        "The limit of the connection check.",
    ),
    (
        "kafka.publish-timeout",
        "Duration",
        Some("5s"),
        "The limit of a whole publish, the confirmation of the cluster included.",
    ),
    (
        "kafka.connect-on-startup",
        "bool",
        Some("true"),
        "Whether an unreachable cluster fails the startup.",
    ),
    (
        "kafka.shutdown-timeout",
        "Duration",
        Some("20s"),
        "How long shutdown waits for running handlers. The application's shutdown deadline is \
         shared with every other service, so keep it well below that.",
    ),
    (
        "kafka.declare",
        "bool",
        Some("true"),
        "Whether missing topics are created.",
    ),
    (
        "kafka.retry.attempts",
        "u32",
        Some("3"),
        "How often a record runs before it goes to the dead-letter topic.",
    ),
    (
        "kafka.retry.delay",
        "Duration",
        Some("1s"),
        "The pause between two runs of a record.",
    ),
];
