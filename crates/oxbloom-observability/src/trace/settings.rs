//! `TracingSettings`: the `management.tracing.*` keys.

use oxbloom_config::{Config, ConfigError};
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::OtlpSettings;

/// The `management.tracing.*` settings of the tracing filter.
///
/// Read with [`from_config`](TracingSettings::from_config). The keys are
/// `management.tracing.enabled` (default `true`) and `management.tracing.trust-incoming`
/// (default `true`). Only keys under `management.tracing` belong to this type; the other
/// `management.*` keys are read by other crates and are ignored here. A key that is not listed
/// is a [`ConfigError`] that names the key and lists the valid ones.
///
/// # Examples
///
/// ```
/// use oxbloom_config::Config;
/// use oxbloom_observability::TracingSettings;
///
/// let config = Config::from_str("[management.tracing]\ntrust-incoming = false")?;
/// let settings = TracingSettings::from_config(&config)?;
/// assert!(settings.enabled);
/// assert!(!settings.trust_incoming);
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct TracingSettings {
    /// `management.tracing.enabled`. Default `true`. This type only records the key and
    /// nothing reads this field. Boot's tracing auto-configuration decides with the string
    /// condition `management.tracing.enabled` and registers no filter unless the value is
    /// missing or `true`; a value that is not a boolean skips the group without an error.
    pub enabled: bool,
    /// `management.tracing.trust-incoming`. Default `true`. When `false`, the incoming
    /// `traceparent` and `tracestate` headers are ignored and every request starts a new trace.
    pub trust_incoming: bool,
    /// The `management.tracing.otlp.*` keys of the span export. Off by default.
    pub otlp: OtlpSettings,
}

impl Default for TracingSettings {
    /// Enabled and trusting incoming headers.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::TracingSettings;
    ///
    /// let settings = TracingSettings::default();
    /// assert!(settings.enabled && settings.trust_incoming);
    /// ```
    fn default() -> Self {
        Self {
            enabled: true,
            trust_incoming: true,
            otlp: OtlpSettings::default(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawTracing {
    enabled: Option<bool>,
    trust_incoming: Option<bool>,
    // Read by `OtlpSettings`; accepted here so that the section is not an unknown key.
    otlp: Option<IgnoredAny>,
}

impl TracingSettings {
    /// The property metadata of every key as `(key, type, default, description)`.
    ///
    /// Boot turns these into `PropertyMetadata` for the configuration tooling.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::TracingSettings;
    ///
    /// let (key, kind, default, _) = TracingSettings::PROPERTIES[1];
    /// assert_eq!((key, kind, default), ("management.tracing.trust-incoming", "boolean", "true"));
    /// ```
    pub const PROPERTIES: &'static [(&'static str, &'static str, &'static str, &'static str)] = &[
        (
            "management.tracing.enabled",
            "boolean",
            "true",
            "Whether the filter that gives every HTTP request a W3C trace context is registered.",
        ),
        (
            "management.tracing.trust-incoming",
            "boolean",
            "true",
            "Whether a valid incoming traceparent is continued; when false, every request starts a new trace.",
        ),
    ];

    /// Reads the settings from the `management.tracing` keys of `config`.
    ///
    /// A missing `management.tracing` section gives the defaults. Fails with
    /// [`ConfigError::Invalid`] for an unknown key and for a value that is not a boolean. The
    /// error names the key and never shows a configured value.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_observability::TracingSettings;
    ///
    /// let config = Config::from_str("[management.tracing]\nenabled = false")?;
    /// assert!(!TracingSettings::from_config(&config)?.enabled);
    ///
    /// let config = Config::from_str("[management.tracing]\nenabled = \"yes\"")?;
    /// assert!(TracingSettings::from_config(&config).is_err());
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn from_config(config: &Config) -> Result<Self, ConfigError> {
        let raw = match config.get::<RawTracing>("management.tracing") {
            Ok(raw) => raw,
            Err(ConfigError::Missing { .. }) => RawTracing::default(),
            Err(e) => return Err(e),
        };
        Ok(Self {
            enabled: raw.enabled.unwrap_or(true),
            trust_incoming: raw.trust_incoming.unwrap_or(true),
            otlp: OtlpSettings::from_config(config)?,
        })
    }
}
