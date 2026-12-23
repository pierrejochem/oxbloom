//! `OtlpSettings`: the `management.tracing.otlp.*` keys.

use std::fmt;
use std::time::Duration;

use oxbloom_config::{Config, ConfigError, Secret};

#[cfg(feature = "otlp")]
use serde::Deserialize;
#[cfg(feature = "otlp")]
use std::collections::BTreeMap;

const SECTION: &str = "management.tracing.otlp";
#[cfg(feature = "otlp")]
const ENABLED: &str = "management.tracing.otlp.enabled";
#[cfg(feature = "otlp")]
const ENDPOINT: &str = "management.tracing.otlp.endpoint";
#[cfg(feature = "otlp")]
const HEADERS: &str = "management.tracing.otlp.headers";
#[cfg(feature = "otlp")]
const TIMEOUT: &str = "management.tracing.otlp.timeout";
#[cfg(feature = "otlp")]
const BATCH_SIZE: &str = "management.tracing.otlp.batch-size";
#[cfg(feature = "otlp")]
const MAX_QUEUE_SIZE: &str = "management.tracing.otlp.max-queue-size";
#[cfg(feature = "otlp")]
const FLUSH_INTERVAL: &str = "management.tracing.otlp.flush-interval";
#[cfg(feature = "otlp")]
const SERVICE_NAME: &str = "management.tracing.otlp.service-name";

const DEFAULT_SERVICE_NAME: &str = "oxbloom";

/// The `management.tracing.otlp.*` settings of the OTLP span export.
///
/// Read with [`from_config`](OtlpSettings::from_config), as a part of
/// [`TracingSettings`](crate::TracingSettings). The type exists in every build with the cargo
/// feature `tracing`; only a build with the feature `otlp` reads the section. The keys are
/// `enabled` (default `false`), `endpoint` (an absolute `http` or `https` URL, required when
/// enabled), `headers` (a table of at most 16 header names to values), `timeout` (default
/// `10s`), `batch-size` (default 512, at most `max-queue-size`), `max-queue-size` (default
/// 2048), `flush-interval` (default `5s`) and `service-name` (default `application.name`, or
/// `oxbloom`).
///
/// `Debug` shows the number of headers and whether an endpoint is set, never a header name, a
/// header value or the endpoint.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use oxbloom_observability::OtlpSettings;
///
/// let settings = OtlpSettings::default();
/// assert!(!settings.enabled);
/// assert_eq!(settings.timeout, Duration::from_secs(10));
/// assert_eq!(settings.max_queue_size, 2048);
/// assert_eq!(settings.service_name, "oxbloom");
/// ```
#[derive(Clone)]
#[non_exhaustive]
pub struct OtlpSettings {
    /// `management.tracing.otlp.enabled`. Default `false`. Boot decides with this key whether
    /// the exporter is registered; the exporter itself does not read it.
    pub enabled: bool,
    /// `management.tracing.otlp.endpoint`. Default none. The base URL of the collector; the
    /// exporter posts to this URL followed by `/v1/traces`.
    pub endpoint: Option<String>,
    /// `management.tracing.otlp.headers`. Default none. Header names in lowercase, sorted by
    /// name; the values are secrets.
    pub headers: Vec<(String, Secret<String>)>,
    /// `management.tracing.otlp.timeout`. Default 10 seconds. The limit of one export attempt.
    pub timeout: Duration,
    /// `management.tracing.otlp.batch-size`. Default 512, or `max-queue-size` when that is
    /// smaller. The number of spans that makes the exporter send at once.
    pub batch_size: usize,
    /// `management.tracing.otlp.max-queue-size`. Default 2048. Spans above this are dropped.
    pub max_queue_size: usize,
    /// `management.tracing.otlp.flush-interval`. Default 5 seconds. The longest a span waits
    /// for a batch to fill.
    pub flush_interval: Duration,
    /// `management.tracing.otlp.service-name`. Default `application.name`, cut at 128 bytes,
    /// or `oxbloom`. The `service.name` resource attribute.
    pub service_name: String,
}

impl Default for OtlpSettings {
    /// Export off, with the default of every other key.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::OtlpSettings;
    ///
    /// let settings = OtlpSettings::default();
    /// assert_eq!(settings.endpoint, None);
    /// assert_eq!(settings.batch_size, 512);
    /// ```
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: None,
            headers: Vec::new(),
            timeout: Duration::from_secs(10),
            batch_size: 512,
            max_queue_size: 2048,
            flush_interval: Duration::from_secs(5),
            service_name: DEFAULT_SERVICE_NAME.to_string(),
        }
    }
}

impl fmt::Debug for OtlpSettings {
    /// Shows the header count and whether an endpoint is set; no header and no URL.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::OtlpSettings;
    ///
    /// let text = format!("{:?}", OtlpSettings::default());
    /// assert!(text.contains("headers: 0"));
    /// ```
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OtlpSettings")
            .field("enabled", &self.enabled)
            .field("endpoint", &self.endpoint.as_ref().map(|_| "<set>"))
            .field("headers", &format_args!("{}", self.headers.len()))
            .field("timeout", &self.timeout)
            .field("batch_size", &self.batch_size)
            .field("max_queue_size", &self.max_queue_size)
            .field("flush_interval", &self.flush_interval)
            .field("service_name", &self.service_name)
            .finish()
    }
}

impl PartialEq for OtlpSettings {
    /// Compares every field; header values are compared through
    /// [`Secret::expose`].
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::OtlpSettings;
    ///
    /// assert_eq!(OtlpSettings::default(), OtlpSettings::default());
    /// ```
    fn eq(&self, other: &Self) -> bool {
        self.enabled == other.enabled
            && self.endpoint == other.endpoint
            && self.timeout == other.timeout
            && self.batch_size == other.batch_size
            && self.max_queue_size == other.max_queue_size
            && self.flush_interval == other.flush_interval
            && self.service_name == other.service_name
            && self.headers.len() == other.headers.len()
            && self
                .headers
                .iter()
                .zip(&other.headers)
                .all(|(a, b)| a.0 == b.0 && a.1.expose() == b.1.expose())
    }
}

#[cfg(feature = "otlp")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawOtlp {
    enabled: Option<bool>,
    endpoint: Option<String>,
    headers: Option<BTreeMap<String, Secret<String>>>,
    timeout: Option<Duration>,
    batch_size: Option<usize>,
    max_queue_size: Option<usize>,
    flush_interval: Option<Duration>,
    service_name: Option<String>,
}

impl OtlpSettings {
    /// The property metadata of every key as `(key, type, default, description)`.
    ///
    /// An empty default means that the key has none. Boot turns these into
    /// `PropertyMetadata` for the configuration tooling.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::OtlpSettings;
    ///
    /// assert_eq!(OtlpSettings::PROPERTIES.len(), 8);
    /// let (key, kind, default, _) = OtlpSettings::PROPERTIES[3];
    /// assert_eq!((key, kind, default), ("management.tracing.otlp.timeout", "Duration", "10s"));
    /// ```
    pub const PROPERTIES: &'static [(&'static str, &'static str, &'static str, &'static str)] = &[
        (
            "management.tracing.otlp.enabled",
            "boolean",
            "false",
            "Whether the server span of every sampled request is sent to an OTLP collector.",
        ),
        (
            "management.tracing.otlp.endpoint",
            "String",
            "",
            "The base URL of the collector, an absolute http or https URL without credentials; /v1/traces is added.",
        ),
        (
            "management.tracing.otlp.headers",
            "table of String to String",
            "",
            "Extra request headers of the export, such as an authorization token; the values are secrets.",
        ),
        (
            "management.tracing.otlp.timeout",
            "Duration",
            "10s",
            "The time limit of one export attempt, from 1ms to 60s.",
        ),
        (
            "management.tracing.otlp.batch-size",
            "usize",
            "512",
            "The number of spans that makes the exporter send a batch, from 1 to 4096 and at most max-queue-size.",
        ),
        (
            "management.tracing.otlp.max-queue-size",
            "usize",
            "2048",
            "The number of finished spans that wait for export, from 1 to 16384; further spans are dropped.",
        ),
        (
            "management.tracing.otlp.flush-interval",
            "Duration",
            "5s",
            "The longest a span waits for its batch to fill, from 100ms to 60s.",
        ),
        (
            "management.tracing.otlp.service-name",
            "String",
            "application.name or oxbloom",
            "The service.name of the exported spans, from 1 to 128 bytes.",
        ),
    ];

    /// Reads the settings from `management.tracing.otlp` and `application.name` of `config`.
    ///
    /// A missing section gives the defaults. Types, unknown keys and limits are checked also
    /// when `enabled` is `false`; the endpoint is required only when it is `true`. A header
    /// name is stored in lowercase and the headers are sorted by name.
    ///
    /// Without the cargo feature `otlp`, any `management.tracing.otlp` section, also one with
    /// `enabled = false`, is an error that names the feature.
    ///
    /// # Errors
    ///
    /// Fails with [`ConfigError::Invalid`] that names the key and never shows a value, for an
    /// unknown key, a value of the wrong type, a limit that is not met, and an endpoint that
    /// is not an absolute `http` or `https` URL with a host, or that holds user information, a
    /// query or a fragment or already ends in `/v1/traces`. Header errors name
    /// `management.tracing.otlp.headers` and never a header name.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_observability::OtlpSettings;
    ///
    /// let settings = OtlpSettings::from_config(&Config::from_str("")?)?;
    /// assert!(!settings.enabled);
    /// # #[cfg(feature = "otlp")]
    /// # {
    /// let config = Config::from_str("[application]\nname = \"shop\"")?;
    /// assert_eq!(OtlpSettings::from_config(&config)?.service_name, "shop");
    /// let config = Config::from_str(
    ///     "[management.tracing.otlp]\nenabled = true\nendpoint = \"http://localhost:4318\"\n\
    ///      max-queue-size = 100",
    /// )?;
    /// let settings = OtlpSettings::from_config(&config)?;
    /// assert!(settings.enabled);
    /// assert_eq!(settings.batch_size, 100);
    ///
    /// let config = Config::from_str("[management.tracing.otlp]\nenabled = true")?;
    /// assert!(OtlpSettings::from_config(&config).is_err());
    /// # }
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn from_config(config: &Config) -> Result<Self, ConfigError> {
        #[cfg(feature = "otlp")]
        {
            read(config)
        }
        #[cfg(not(feature = "otlp"))]
        {
            match config.get::<serde::de::IgnoredAny>(SECTION) {
                Err(ConfigError::Missing { .. }) => Ok(Self::default()),
                _ => Err(ConfigError::invalid(
                    SECTION,
                    "needs the cargo feature `otlp` of oxbloom-observability",
                )),
            }
        }
    }
}

#[cfg(feature = "otlp")]
fn read(config: &Config) -> Result<OtlpSettings, ConfigError> {
    let raw = match config.get::<RawOtlp>(SECTION) {
        Ok(raw) => raw,
        Err(ConfigError::Missing { .. }) => RawOtlp::default(),
        Err(ConfigError::Invalid {
            key,
            message,
            origin,
        }) => {
            // A wrong type below the headers table could name a header; name the table.
            return Err(if key.starts_with(HEADERS) {
                ConfigError::Invalid {
                    key: HEADERS.to_string(),
                    message: "must be a table of header names to string values".to_string(),
                    origin,
                }
            } else {
                ConfigError::Invalid {
                    key,
                    message,
                    origin,
                }
            });
        }
        Err(e) => return Err(e),
    };
    let defaults = OtlpSettings::default();
    let enabled = raw.enabled.unwrap_or(false);
    if let Some(endpoint) = &raw.endpoint {
        crate::trace::otlp::traces_url(endpoint)?;
    } else if enabled {
        return Err(ConfigError::invalid(
            ENDPOINT,
            format!("is required when {ENABLED} is true"),
        ));
    }
    let headers = headers(raw.headers.unwrap_or_default().into_iter())?;
    let timeout = within(raw.timeout, defaults.timeout, TIMEOUT, 1, 60_000)?;
    let max_queue_size = within_count(
        raw.max_queue_size,
        defaults.max_queue_size,
        MAX_QUEUE_SIZE,
        16_384,
    )?;
    let batch_size = match raw.batch_size {
        Some(n) if n > max_queue_size && (1..=4096).contains(&n) => {
            return Err(ConfigError::invalid(
                BATCH_SIZE,
                format!("must be at most {MAX_QUEUE_SIZE}"),
            ));
        }
        other => within_count(
            other,
            defaults.batch_size.min(max_queue_size),
            BATCH_SIZE,
            4096,
        )?,
    };
    let flush_interval = within(
        raw.flush_interval,
        defaults.flush_interval,
        FLUSH_INTERVAL,
        100,
        60_000,
    )?;
    let service_name = match raw.service_name {
        Some(name) if name.is_empty() || name.len() > 128 => {
            return Err(ConfigError::invalid(
                SERVICE_NAME,
                "must be 1 to 128 bytes long",
            ));
        }
        Some(name) => name,
        None => application_name(config)?,
    };
    Ok(OtlpSettings {
        enabled,
        endpoint: raw.endpoint,
        headers,
        timeout,
        batch_size,
        max_queue_size,
        flush_interval,
        service_name,
    })
}

/// Checks hand-built settings with the limits of [`OtlpSettings::from_config`]: the endpoint is
/// required and valid, and every number, the service name and the headers are within their
/// limits. Returns the headers with lowercase names, sorted by name. No error shows a value.
#[cfg(feature = "otlp")]
pub(crate) fn validate(
    settings: &OtlpSettings,
) -> Result<Vec<(String, Secret<String>)>, ConfigError> {
    let Some(endpoint) = &settings.endpoint else {
        return Err(ConfigError::invalid(
            ENDPOINT,
            "is required by the OTLP exporter",
        ));
    };
    crate::trace::otlp::traces_url(endpoint)?;
    within(Some(settings.timeout), settings.timeout, TIMEOUT, 1, 60_000)?;
    let queue = within_count(
        Some(settings.max_queue_size),
        settings.max_queue_size,
        MAX_QUEUE_SIZE,
        16_384,
    )?;
    within_count(
        Some(settings.batch_size),
        settings.batch_size,
        BATCH_SIZE,
        4096,
    )?;
    if settings.batch_size > queue {
        return Err(ConfigError::invalid(
            BATCH_SIZE,
            format!("must be at most {MAX_QUEUE_SIZE}"),
        ));
    }
    within(
        Some(settings.flush_interval),
        settings.flush_interval,
        FLUSH_INTERVAL,
        100,
        60_000,
    )?;
    if settings.service_name.is_empty() || settings.service_name.len() > 128 {
        return Err(ConfigError::invalid(
            SERVICE_NAME,
            "must be 1 to 128 bytes long",
        ));
    }
    headers(settings.headers.iter().cloned())
}

#[cfg(feature = "otlp")]
fn within(
    value: Option<Duration>,
    default: Duration,
    key: &str,
    min_ms: u64,
    max_ms: u64,
) -> Result<Duration, ConfigError> {
    let value = value.unwrap_or(default);
    if value < Duration::from_millis(min_ms) || value > Duration::from_millis(max_ms) {
        return Err(ConfigError::invalid(
            key,
            format!("must be from {min_ms}ms to {max_ms}ms"),
        ));
    }
    Ok(value)
}

#[cfg(feature = "otlp")]
fn within_count(
    value: Option<usize>,
    default: usize,
    key: &str,
    max: usize,
) -> Result<usize, ConfigError> {
    let value = value.unwrap_or(default);
    if value == 0 || value > max {
        return Err(ConfigError::invalid(
            key,
            format!("must be from 1 to {max}"),
        ));
    }
    Ok(value)
}

#[cfg(feature = "otlp")]
fn application_name(config: &Config) -> Result<String, ConfigError> {
    let name = match config.get::<String>("application.name") {
        Ok(name) => name,
        Err(ConfigError::Missing { .. }) => return Ok(DEFAULT_SERVICE_NAME.to_string()),
        Err(e) => return Err(e),
    };
    let mut end = name.len().min(128);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    Ok(if end == 0 {
        DEFAULT_SERVICE_NAME.to_string()
    } else {
        name[..end].to_string()
    })
}

#[cfg(feature = "otlp")]
const FORBIDDEN_HEADERS: [&str; 8] = [
    "content-type",
    "content-length",
    "host",
    "transfer-encoding",
    "connection",
    "te",
    "upgrade",
    "traceparent",
];

/// Checks the header table and returns it with lowercase names, sorted by name. No error shows
/// a name or a value.
#[cfg(feature = "otlp")]
fn headers(
    raw: impl ExactSizeIterator<Item = (String, Secret<String>)>,
) -> Result<Vec<(String, Secret<String>)>, ConfigError> {
    let refuse = |message: &str| ConfigError::invalid(HEADERS, message);
    if raw.len() > 16 {
        return Err(refuse("must have at most 16 entries"));
    }
    let mut out: Vec<(String, Secret<String>)> = Vec::with_capacity(raw.len());
    for (name, value) in raw {
        if name.len() > 64 {
            return Err(refuse("names must be at most 64 bytes"));
        }
        let Ok(parsed) = http::HeaderName::from_bytes(name.as_bytes()) else {
            return Err(refuse("names must be valid HTTP header names"));
        };
        let lower = parsed.as_str().to_string();
        if FORBIDDEN_HEADERS.contains(&lower.as_str()) {
            return Err(refuse(
                "a name is set by Oxbloom or by the connection and cannot be configured",
            ));
        }
        if out.iter().any(|(seen, _)| *seen == lower) {
            return Err(refuse("names must be unique, ignoring case"));
        }
        let text = value.expose();
        let visible = text
            .bytes()
            .all(|b| (0x21..=0x7e).contains(&b) || b == b' ' || b == b'\t');
        let edge = |b: Option<u8>| matches!(b, Some(b' ' | b'\t'));
        if text.len() > 1024
            || !visible
            || edge(text.bytes().next())
            || edge(text.bytes().next_back())
        {
            return Err(refuse(
                "values must be at most 1024 bytes of visible ASCII, spaces and tabs, without leading or trailing whitespace",
            ));
        }
        out.push((lower, value));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}
