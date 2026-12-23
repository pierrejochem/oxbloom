//! `MetricsSettings`: the `management.metrics.*` keys.

use oxbloom_config::{Config, ConfigError};
use serde::Deserialize;

use crate::Limits;

const MAX_METERS: &str = "management.metrics.max-meters";
const MAX_SERIES: &str = "management.metrics.max-series";
const BUCKETS: &str = "management.metrics.timer.buckets";
const MAX_BUCKETS: usize = 30;
const MAX_BUCKET_SECONDS: f64 = 3600.0;

/// The `management.metrics.*` settings of the metrics registry.
///
/// Read with [`from_config`](MetricsSettings::from_config). The keys are
/// `management.metrics.enabled` (default `true`), `management.metrics.max-meters` (default
/// 10000), `management.metrics.max-series` (default 1000), `management.metrics.timer.buckets`
/// (seconds; default `0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10`) and
/// `management.metrics.http-server.enabled` (default `true`). Only keys under
/// `management.metrics` belong to this type; the other `management.*` keys are read by other
/// crates and are ignored here. A key that is not listed, directly under `management.metrics`,
/// `management.metrics.timer` or `management.metrics.http-server`, is a [`ConfigError`] that
/// names the key and lists the valid ones, as under `ssl`.
///
/// # Examples
///
/// ```
/// use oxbloom_config::Config;
/// use oxbloom_observability::MetricsSettings;
///
/// let config = Config::from_str("[management.metrics]\nmax-series = 50")?;
/// let settings = MetricsSettings::from_config(&config)?;
/// assert_eq!(settings.max_series, 50);
/// assert_eq!(settings.max_meters, 10000);
/// assert!(settings.http_server_enabled);
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct MetricsSettings {
    /// `management.metrics.enabled`. Default `true`. This type only records the key; boot's
    /// metrics auto-configuration reads it and registers nothing when it is not `true`.
    pub enabled: bool,
    /// `management.metrics.max-meters`: the most distinct meter names. At least 1.
    pub max_meters: usize,
    /// `management.metrics.max-series`: the most tag combinations per meter name. At least 1.
    pub max_series: usize,
    /// `management.metrics.timer.buckets`: the timer bucket bounds in seconds. 1 to 30 entries,
    /// each finite, above 0 and at most 3600, strictly ascending.
    pub buckets: Vec<f64>,
    /// `management.metrics.http-server.enabled`. Default `true`. Boot registers the request
    /// timer filter only when it is `true`.
    pub http_server_enabled: bool,
}

impl Default for MetricsSettings {
    /// The defaults of the spec: enabled, 10000 meters, 1000 series per meter, the 11 default
    /// buckets and the request timer on.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::MetricsSettings;
    ///
    /// let settings = MetricsSettings::default();
    /// assert_eq!(settings.max_meters, 10000);
    /// assert_eq!(settings.buckets.len(), 11);
    /// ```
    fn default() -> Self {
        let limits = Limits::default();
        Self {
            enabled: true,
            max_meters: limits.max_meters,
            max_series: limits.max_series,
            buckets: limits.buckets,
            http_server_enabled: true,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawMetrics {
    enabled: Option<bool>,
    max_meters: Option<usize>,
    max_series: Option<usize>,
    timer: RawTimer,
    http_server: RawHttpServer,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawTimer {
    buckets: Option<Vec<f64>>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawHttpServer {
    enabled: Option<bool>,
}

impl MetricsSettings {
    /// The property metadata of every key as `(key, type, default, description)`.
    ///
    /// Boot turns these into `PropertyMetadata` for the configuration tooling.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::MetricsSettings;
    ///
    /// let (key, kind, default, _) = MetricsSettings::PROPERTIES[1];
    /// assert_eq!((key, kind, default), ("management.metrics.max-meters", "integer", "10000"));
    /// ```
    pub const PROPERTIES: &'static [(&'static str, &'static str, &'static str, &'static str)] = &[
        (
            "management.metrics.enabled",
            "boolean",
            "true",
            "Whether the metrics registry and the metrics endpoints are registered.",
        ),
        (
            "management.metrics.max-meters",
            "integer",
            "10000",
            "The most distinct meter names; a new name over the limit gets a meter that is not exported.",
        ),
        (
            "management.metrics.max-series",
            "integer",
            "1000",
            "The most tag combinations of one meter name; a new combination over the limit is not exported.",
        ),
        (
            "management.metrics.timer.buckets",
            "list of numbers",
            "[0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10]",
            "The timer bucket bounds in seconds, from 1 to 30 values above 0 and at most 3600, strictly ascending.",
        ),
        (
            "management.metrics.http-server.enabled",
            "boolean",
            "true",
            "Whether the filter that times every HTTP request is registered.",
        ),
    ];

    /// Reads the settings from the `management.metrics` keys of `config`.
    ///
    /// A missing `management.metrics` section gives the defaults. Fails with
    /// [`ConfigError::Invalid`] for an unknown key, for a wrong type, for a `max-meters` or
    /// `max-series` of 0 and for `timer.buckets` that are not 1 to 30 finite numbers above 0 and
    /// at most 3600 in strictly ascending order. The error names the key and never shows a
    /// configured value.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_observability::MetricsSettings;
    ///
    /// let config = Config::from_str("[management.metrics]\nmax-meters = 0")?;
    /// assert!(MetricsSettings::from_config(&config).is_err());
    ///
    /// let config = Config::from_str("[management.metrics.timer]\nbuckets = [0.1, 1]")?;
    /// assert_eq!(MetricsSettings::from_config(&config)?.buckets, vec![0.1, 1.0]);
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn from_config(config: &Config) -> Result<Self, ConfigError> {
        let raw = match config.get::<RawMetrics>("management.metrics") {
            Ok(raw) => raw,
            Err(ConfigError::Missing { .. }) => RawMetrics::default(),
            Err(e) => return Err(e),
        };
        let defaults = Self::default();
        let max_meters = at_least_one(raw.max_meters, defaults.max_meters, MAX_METERS)?;
        let max_series = at_least_one(raw.max_series, defaults.max_series, MAX_SERIES)?;
        let buckets = match raw.timer.buckets {
            Some(buckets) => {
                check_buckets(&buckets)?;
                buckets
            }
            None => defaults.buckets,
        };
        Ok(Self {
            enabled: raw.enabled.unwrap_or(true),
            max_meters,
            max_series,
            buckets,
            http_server_enabled: raw.http_server.enabled.unwrap_or(true),
        })
    }

    /// The registry limits and timer buckets of these settings.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::MetricsSettings;
    ///
    /// let settings = MetricsSettings { max_series: 5, ..MetricsSettings::default() };
    /// assert_eq!(settings.limits().max_series, 5);
    /// ```
    pub fn limits(&self) -> Limits {
        Limits {
            max_meters: self.max_meters,
            max_series: self.max_series,
            buckets: self.buckets.clone(),
        }
    }
}

/// A limit that is missing gives the default; 0 is an error that names the key.
fn at_least_one(value: Option<usize>, default: usize, key: &str) -> Result<usize, ConfigError> {
    match value {
        None => Ok(default),
        Some(0) => Err(ConfigError::invalid(key, "must be at least 1")),
        Some(n) => Ok(n),
    }
}

/// Checks the bucket rules. The error names the key, never a bucket value.
fn check_buckets(buckets: &[f64]) -> Result<(), ConfigError> {
    if buckets.is_empty() || buckets.len() > MAX_BUCKETS {
        return Err(ConfigError::invalid(
            BUCKETS,
            "must have from 1 to 30 entries",
        ));
    }
    if buckets
        .iter()
        .any(|b| !b.is_finite() || *b <= 0.0 || *b > MAX_BUCKET_SECONDS)
    {
        return Err(ConfigError::invalid(
            BUCKETS,
            "each entry must be a number above 0 and at most 3600",
        ));
    }
    if buckets.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(ConfigError::invalid(
            BUCKETS,
            "entries must be in strictly ascending order",
        ));
    }
    Ok(())
}
