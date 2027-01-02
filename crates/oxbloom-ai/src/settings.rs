//! Reads the `ai.*` keys into an [`AiSettings`] and validates them.
//!
//! These settings guard an API key. `base-url` is parsed by [`url::Url`], the checked and
//! normalised form is the one that is kept, and no error holds a value.

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use oxbloom_config::{Config, ConfigError, Secret};
use serde::Deserialize;
use url::{Host, Url};

use crate::DEFAULT_PROVIDER;

const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const OPENAI_HOST: &str = "api.openai.com";
const ANTHROPIC_TIMEOUT: Duration = Duration::from_secs(600);
const OPENAI_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_MAX_RETRIES: u32 = 2;
const MOST_MAX_RETRIES: u32 = 10;
const ANTHROPIC_MAX_TOKENS: u32 = 16_000;
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_MAX_BATCH_SIZE: usize = 32;
const MOST_MAX_BATCH_SIZE: usize = 2048;

/// The protocol of a provider, the value of `kind`.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::{AiSettings, ProviderKind};
/// use oxbloom_config::Config;
///
/// let config = Config::from_str("[ai]\nkind = \"openai\"\nmodel = \"m\"")?;
/// let settings = AiSettings::from_config(&config)?;
/// assert_eq!(settings.providers[0].kind, ProviderKind::OpenAi);
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProviderKind {
    /// `anthropic`.
    Anthropic,
    /// `openai`: the OpenAI-compatible chat protocol.
    OpenAi,
}

/// The name of the token limit in an OpenAI-compatible request, the value of
/// `max-tokens-field`.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::{AiSettings, MaxTokensField};
/// use oxbloom_config::Config;
///
/// let config = Config::from_str("[ai]\nkind = \"openai\"\nmodel = \"m\"")?;
/// let settings = AiSettings::from_config(&config)?;
/// assert_eq!(settings.providers[0].max_tokens_field, MaxTokensField::MaxCompletionTokens);
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MaxTokensField {
    /// `max_tokens`.
    MaxTokens,
    /// `max_completion_tokens`.
    MaxCompletionTokens,
}

/// How much work an Anthropic model puts into a reply, the value of `effort`.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::{AiSettings, Effort};
/// use oxbloom_config::Config;
///
/// let config = Config::from_str(
///     "[ai]\nkind = \"anthropic\"\nmodel = \"m\"\napi-key = \"k\"\neffort = \"high\"",
/// )?;
/// let settings = AiSettings::from_config(&config)?;
/// assert_eq!(settings.providers[0].effort, Some(Effort::High));
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Effort {
    /// `low`.
    Low,
    /// `medium`.
    Medium,
    /// `high`.
    High,
    /// `xhigh`.
    XHigh,
    /// `max`.
    Max,
}

/// The settings of one provider: `ai.*` for the default one and `ai.providers.<name>.*` for a
/// named one.
///
/// The `Debug` output holds no configured text: it redacts the key, `base_url` (a gateway can
/// carry a token in its path), `model` and `ssl_bundle`. Build it with
/// [`AiSettings::from_config`].
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use oxbloom_ai::AiSettings;
/// use oxbloom_config::Config;
///
/// let config = Config::from_str(
///     "[ai]\nkind = \"anthropic\"\nmodel = \"m\"\napi-key = \"sk-1\"",
/// )?;
/// let provider = &AiSettings::from_config(&config)?.providers[0];
/// assert_eq!(provider.base_url, "https://api.anthropic.com");
/// assert_eq!(provider.timeout, Duration::from_secs(600));
/// assert!(!format!("{provider:?}").contains("sk-1"));
/// assert!(!format!("{provider:?}").contains("api.anthropic.com"));
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Clone)]
#[non_exhaustive]
pub struct ProviderSettings {
    /// `default` for the `ai.*` keys, otherwise the name under `ai.providers`.
    pub name: String,
    /// The protocol.
    pub kind: ProviderKind,
    /// The model of a request that names none.
    pub model: String,
    /// The API key. Required for `anthropic`. A secret, never shown by `Debug`.
    pub api_key: Option<Secret<String>>,
    /// The endpoint, without a trailing `/`: `https`, or `http` to a loopback host.
    pub base_url: String,
    /// The limit of one attempt.
    pub timeout: Duration,
    /// How often a call is repeated, at most 10. Default 2.
    pub max_retries: u32,
    /// The token limit of a request that sets none. Default 16000 for `anthropic`, none for
    /// `openai`.
    pub max_tokens: Option<u32>,
    /// The name of the token limit on the wire. Only `openai` can set it.
    pub max_tokens_field: MaxTokensField,
    /// The size limit of a response body in bytes. Default 8 MiB.
    pub max_response_bytes: usize,
    /// The longest wait for the next data of a stream.
    pub stream_idle_timeout: Duration,
    /// The name of the SSL bundle with the trust roots or client certificate. The caller
    /// resolves the name.
    pub ssl_bundle: Option<String>,
    /// The effort, sent when set. Only `anthropic` can set it.
    pub effort: Option<Effort>,
    /// Whether the server may fall back to another model on a refusal. Default true. Only
    /// `anthropic` can set it.
    pub refusal_fallback: bool,
}

impl fmt::Debug for ProviderSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted = "<redacted>";
        f.debug_struct("ProviderSettings")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("model", &redacted)
            .field("api_key", &self.api_key)
            .field("base_url", &redacted)
            .field("timeout", &self.timeout)
            .field("max_retries", &self.max_retries)
            .field("max_tokens", &self.max_tokens)
            .field("max_tokens_field", &self.max_tokens_field)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("stream_idle_timeout", &self.stream_idle_timeout)
            .field("ssl_bundle", &self.ssl_bundle.as_ref().map(|_| redacted))
            .field("effort", &self.effort)
            .field("refusal_fallback", &self.refusal_fallback)
            .finish()
    }
}

impl ProviderSettings {
    /// The configuration key of this provider: `ai` or `ai.providers.<name>`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_ai::AiSettings;
    /// use oxbloom_config::Config;
    ///
    /// let config = Config::from_str("[ai.providers.local]\nkind = \"openai\"\nmodel = \"m\"")?;
    /// let settings = AiSettings::from_config(&config)?;
    /// assert_eq!(settings.providers[0].config_prefix(), "ai.providers.local");
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn config_prefix(&self) -> String {
        if self.name == DEFAULT_PROVIDER {
            "ai".to_string()
        } else {
            format!("ai.providers.{}", self.name)
        }
    }

    /// Whether the host of `base_url` is `localhost`, a name below `.localhost`, or a loopback or
    /// unspecified address, `http` or `https`. A name may end with a dot, and an IPv4 address may
    /// be mapped to IPv6. This is wider than the hosts for which `base-url` may be `http`.
    /// A client passed to `with_client` of an adapter must not use a proxy when this is true,
    /// or the key and the prompt leave the machine.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_ai::AiSettings;
    /// use oxbloom_config::Config;
    ///
    /// let config = Config::from_str(
    ///     "[ai]\nkind = \"openai\"\nmodel = \"m\"\nbase-url = \"https://localhost:8443/v1\"",
    /// )?;
    /// let provider = &AiSettings::from_config(&config)?.providers[0];
    /// assert!(provider.is_loopback());
    ///
    /// // The client, with the feature `openai` or `anthropic`.
    /// # #[cfg(any(feature = "openai", feature = "anthropic"))]
    /// # {
    /// use oxbloom_http_client::ClientBuilder;
    ///
    /// let mut builder = ClientBuilder::new().follow_redirects(0);
    /// if provider.is_loopback() {
    ///     builder = builder.no_proxy();
    /// }
    /// let client = builder.build()?;
    /// # }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn is_loopback(&self) -> bool {
        Url::parse(&self.base_url).is_ok_and(|url| bypasses_proxy(&url))
    }
}

/// The settings of one embedding provider: `ai.embeddings.*` for the default one and
/// `ai.embeddings.providers.<name>.*` for a named one.
///
/// The `Debug` output holds no configured text, as that of [`ProviderSettings`]. Build it with
/// [`AiSettings::from_config`].
///
/// # Examples
///
/// ```
/// use oxbloom_ai::AiSettings;
/// use oxbloom_config::Config;
///
/// let config = Config::from_str("[ai.embeddings]\nkind = \"openai\"\nmodel = \"m\"")?;
/// let provider = &AiSettings::from_config(&config)?.embeddings[0];
/// assert_eq!(provider.max_batch_size, 32);
/// assert!(!format!("{provider:?}").contains("api.openai.com"));
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Clone)]
#[non_exhaustive]
pub struct EmbeddingSettings {
    /// `default` for the `ai.embeddings.*` keys, otherwise the name under
    /// `ai.embeddings.providers`.
    pub name: String,
    /// The protocol; only [`ProviderKind::OpenAi`] has embeddings.
    pub kind: ProviderKind,
    /// The model of a request that names none.
    pub model: String,
    /// The API key. A secret, never shown by `Debug`.
    pub api_key: Option<Secret<String>>,
    /// The endpoint, without a trailing `/`: `https`, or `http` to a loopback host.
    pub base_url: String,
    /// The limit of one attempt.
    pub timeout: Duration,
    /// How often a request is repeated, at most 10. Default 2.
    pub max_retries: u32,
    /// The size limit of one response body in bytes. Default 8 MiB.
    pub max_response_bytes: usize,
    /// The name of the SSL bundle. The caller resolves the name.
    pub ssl_bundle: Option<String>,
    /// The most texts of one request, 1 to 2048. Default 32.
    pub max_batch_size: usize,
    /// The length of the vectors, sent when set.
    pub dimensions: Option<u32>,
}

impl fmt::Debug for EmbeddingSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted = "<redacted>";
        f.debug_struct("EmbeddingSettings")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("model", &redacted)
            .field("api_key", &self.api_key)
            .field("base_url", &redacted)
            .field("timeout", &self.timeout)
            .field("max_retries", &self.max_retries)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("ssl_bundle", &self.ssl_bundle.as_ref().map(|_| redacted))
            .field("max_batch_size", &self.max_batch_size)
            .field("dimensions", &self.dimensions)
            .finish()
    }
}

impl EmbeddingSettings {
    /// The configuration key of this provider: `ai.embeddings` or
    /// `ai.embeddings.providers.<name>`.
    ///
    /// ```
    /// use oxbloom_ai::AiSettings;
    /// use oxbloom_config::Config;
    ///
    /// let config = Config::from_str("[ai.embeddings]\nkind = \"openai\"\nmodel = \"m\"")?;
    /// let settings = AiSettings::from_config(&config)?;
    /// assert_eq!(settings.embeddings[0].config_prefix(), "ai.embeddings");
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn config_prefix(&self) -> String {
        if self.name == DEFAULT_PROVIDER {
            "ai.embeddings".to_string()
        } else {
            format!("ai.embeddings.providers.{}", self.name)
        }
    }

    /// Whether the host of `base_url` is a loopback one, as
    /// [`ProviderSettings::is_loopback`] has it.
    ///
    /// ```
    /// use oxbloom_ai::AiSettings;
    /// use oxbloom_config::Config;
    ///
    /// let config = Config::from_str(
    ///     "[ai.embeddings]\nkind = \"openai\"\nmodel = \"m\"\n\
    ///      base-url = \"http://localhost:8080/v1\"",
    /// )?;
    /// assert!(AiSettings::from_config(&config)?.embeddings[0].is_loopback());
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn is_loopback(&self) -> bool {
        Url::parse(&self.base_url).is_ok_and(|url| bypasses_proxy(&url))
    }
}

/// The providers of the `ai.*` keys.
///
/// Provider names with a dash are best set in the configuration file: an environment variable
/// override such as `..._AI__PROVIDERS__MY_LLM__API_KEY` spells the name `my_llm`, which is
/// refused. Keep the key out of the file with a placeholder: `api-key = "${MY_LLM_KEY}"`.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::AiSettings;
/// use oxbloom_config::Config;
///
/// let config = Config::from_str(
///     "[ai]\nkind = \"openai\"\nmodel = \"m\"\n\
///      [ai.providers.local]\nkind = \"openai\"\nmodel = \"llama3.2\"\n\
///      base-url = \"http://localhost:11434/v1\"",
/// )?;
/// let settings = AiSettings::from_config(&config)?;
/// let names: Vec<_> = settings.providers.iter().map(|p| p.name.as_str()).collect();
/// assert_eq!(names, ["default", "local"]);
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct AiSettings {
    /// The chat providers: `default` first when configured, then the named ones in name order.
    pub providers: Vec<ProviderSettings>,
    /// The embedding providers of `ai.embeddings.*`, in the same order.
    pub embeddings: Vec<EmbeddingSettings>,
}

/// The keys of the default provider and, with `providers` unset, of a named one.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Raw {
    providers: Option<BTreeMap<String, Raw>>,
    /// Only below `ai` itself.
    embeddings: Option<Box<RawEmbeddings>>,
    kind: Option<String>,
    model: Option<String>,
    api_key: Option<Secret<String>>,
    base_url: Option<String>,
    timeout: Option<Duration>,
    max_retries: Option<u32>,
    max_tokens: Option<u32>,
    max_tokens_field: Option<String>,
    max_response_bytes: Option<usize>,
    stream_idle_timeout: Option<Duration>,
    ssl_bundle: Option<String>,
    effort: Option<String>,
    refusal_fallback: Option<bool>,
}

/// The keys of the default embedding provider and, with `providers` unset, of a named one.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawEmbeddings {
    providers: Option<BTreeMap<String, RawEmbeddings>>,
    kind: Option<String>,
    model: Option<String>,
    api_key: Option<Secret<String>>,
    base_url: Option<String>,
    timeout: Option<Duration>,
    max_retries: Option<u32>,
    max_response_bytes: Option<usize>,
    ssl_bundle: Option<String>,
    max_batch_size: Option<usize>,
    dimensions: Option<u32>,
}

impl RawEmbeddings {
    /// Whether none of the keys of a provider is set.
    fn is_empty(&self) -> bool {
        self.kind.is_none()
            && self.model.is_none()
            && self.api_key.is_none()
            && self.base_url.is_none()
            && self.timeout.is_none()
            && self.max_retries.is_none()
            && self.max_response_bytes.is_none()
            && self.ssl_bundle.is_none()
            && self.max_batch_size.is_none()
            && self.dimensions.is_none()
    }
}

impl Raw {
    /// Whether none of the keys of a provider is set.
    fn is_empty(&self) -> bool {
        self.kind.is_none()
            && self.model.is_none()
            && self.api_key.is_none()
            && self.base_url.is_none()
            && self.timeout.is_none()
            && self.max_retries.is_none()
            && self.max_tokens.is_none()
            && self.max_tokens_field.is_none()
            && self.max_response_bytes.is_none()
            && self.stream_idle_timeout.is_none()
            && self.ssl_bundle.is_none()
            && self.effort.is_none()
            && self.refusal_fallback.is_none()
    }
}

impl AiSettings {
    /// Reads the settings from the `ai` section of `config`. A missing section gives no
    /// providers. The keys of `ai` form the provider `default`; `ai.providers.<name>` holds
    /// the others, which inherit nothing from it. `ai.embeddings` does the same for the
    /// embedding providers, which inherit nothing from the chat providers.
    ///
    /// # Errors
    ///
    /// Fails with a [`ConfigError`] naming the full key, and never the value, for a missing or
    /// empty `kind` or `model`, an unknown `kind`, a missing `api-key` for `anthropic`, an
    /// `api-key` that is blank or cannot be a header value, an unknown key (also a key of the
    /// other kind), a value of the wrong type, a `base-url` that is not `https` or `http` to
    /// a loopback host or has user info, a query or a fragment, a zero `timeout` or
    /// `max-response-bytes`, a `max-tokens` of zero, a `max-retries` above 10, an empty `ssl-bundle`, an unknown
    /// `max-tokens-field` or `effort`, and a provider name outside `[a-z0-9-]+` or equal to
    /// `default`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_ai::AiSettings;
    /// use oxbloom_config::Config;
    ///
    /// let config = Config::from_str(
    ///     "[ai]\nkind = \"openai\"\nmodel = \"m\"\nbase-url = \"http://example.com/v1\"",
    /// )?;
    /// let err = AiSettings::from_config(&config).unwrap_err();
    /// assert!(err.to_string().contains("ai.base-url"));
    /// assert!(!err.to_string().contains("example.com"));
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn from_config(config: &Config) -> Result<Self, ConfigError> {
        let mut raw = match config.get::<Raw>("ai") {
            Ok(raw) => raw,
            Err(ConfigError::Missing { .. }) => Raw::default(),
            Err(e) => return Err(name_unknown_key(e)),
        };
        let embeddings = embedding_providers(raw.embeddings.take())?;
        let named = raw.providers.take().unwrap_or_default();
        let mut providers = Vec::new();
        if !raw.is_empty() {
            providers.push(provider(DEFAULT_PROVIDER, "ai", raw)?);
        }
        for (name, raw) in named {
            let key = format!("ai.providers.{name}");
            check_name(&name, &key)?;
            if raw.providers.is_some() {
                return Err(ConfigError::invalid(
                    format!("{key}.providers"),
                    "unknown key",
                ));
            }
            if raw.embeddings.is_some() {
                return Err(ConfigError::invalid(
                    format!("{key}.embeddings"),
                    "unknown key",
                ));
            }
            providers.push(provider(&name, &key, raw)?);
        }
        Ok(Self {
            providers,
            embeddings,
        })
    }
}

/// The providers of `ai.embeddings`.
fn embedding_providers(
    raw: Option<Box<RawEmbeddings>>,
) -> Result<Vec<EmbeddingSettings>, ConfigError> {
    let mut providers = Vec::new();
    let Some(mut raw) = raw else {
        return Ok(providers);
    };
    let named = raw.providers.take().unwrap_or_default();
    if !raw.is_empty() {
        providers.push(embedding(DEFAULT_PROVIDER, "ai.embeddings", *raw)?);
    }
    for (name, raw) in named {
        let key = format!("ai.embeddings.providers.{name}");
        check_name(&name, &key)?;
        if raw.providers.is_some() {
            return Err(ConfigError::invalid(
                format!("{key}.providers"),
                "unknown key",
            ));
        }
        providers.push(embedding(&name, &key, raw)?);
    }
    Ok(providers)
}

/// Whether `name` may name a provider at `key`.
fn check_name(name: &str, key: &str) -> Result<(), ConfigError> {
    if !is_valid_name(name) {
        return Err(ConfigError::invalid(
            key,
            "the provider name must consist of lowercase letters, digits and `-`",
        ));
    }
    if name == DEFAULT_PROVIDER {
        return Err(ConfigError::invalid(
            key,
            "`default` is the provider of the keys above `providers`; use another name",
        ));
    }
    Ok(())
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

fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn provider(name: &str, prefix: &str, raw: Raw) -> Result<ProviderSettings, ConfigError> {
    let invalid = |field: &str, message: &str| {
        Err(ConfigError::invalid(format!("{prefix}.{field}"), message))
    };
    let kind = match raw.kind.as_deref() {
        Some("anthropic") => ProviderKind::Anthropic,
        Some("openai") => ProviderKind::OpenAi,
        None => return invalid("kind", "is required"),
        Some(_) => return invalid("kind", "must be `anthropic` or `openai`"),
    };
    let anthropic = kind == ProviderKind::Anthropic;
    if anthropic && raw.max_tokens_field.is_some() {
        return invalid("max-tokens-field", "is only for `kind = \"openai\"`");
    }
    if !anthropic && raw.effort.is_some() {
        return invalid("effort", "is only for `kind = \"anthropic\"`");
    }
    if !anthropic && raw.refusal_fallback.is_some() {
        return invalid("refusal-fallback", "is only for `kind = \"anthropic\"`");
    }
    let model = required_model(prefix, raw.model)?;
    check_key(prefix, raw.api_key.as_ref())?;
    if anthropic && raw.api_key.is_none() {
        return invalid("api-key", "is required");
    }
    let default_url = if anthropic {
        ANTHROPIC_BASE_URL
    } else {
        OPENAI_BASE_URL
    };
    let url = checked_url(prefix, raw.base_url.as_deref().unwrap_or(default_url))?;
    let default_timeout = if anthropic {
        ANTHROPIC_TIMEOUT
    } else {
        OPENAI_TIMEOUT
    };
    let timeout = checked_timeout(prefix, raw.timeout.unwrap_or(default_timeout))?;
    let max_retries = checked_retries(prefix, raw.max_retries)?;
    if raw.max_tokens == Some(0) {
        return invalid("max-tokens", "must be above zero");
    }
    let max_response_bytes = checked_response_bytes(prefix, raw.max_response_bytes)?;
    let stream_idle_timeout = raw.stream_idle_timeout.unwrap_or(STREAM_IDLE_TIMEOUT);
    if stream_idle_timeout.is_zero() {
        return invalid("stream-idle-timeout", "must be longer than zero");
    }
    let max_tokens_field = match raw.max_tokens_field.as_deref() {
        Some("max_tokens") => MaxTokensField::MaxTokens,
        Some("max_completion_tokens") => MaxTokensField::MaxCompletionTokens,
        Some(_) => {
            return invalid(
                "max-tokens-field",
                "must be `max_tokens` or `max_completion_tokens`",
            );
        }
        None if !anthropic && url.host_str() == Some(OPENAI_HOST) => {
            MaxTokensField::MaxCompletionTokens
        }
        None => MaxTokensField::MaxTokens,
    };
    let effort = match raw.effort.as_deref() {
        None => None,
        Some("low") => Some(Effort::Low),
        Some("medium") => Some(Effort::Medium),
        Some("high") => Some(Effort::High),
        Some("xhigh") => Some(Effort::XHigh),
        Some("max") => Some(Effort::Max),
        Some(_) => {
            return invalid(
                "effort",
                "must be `low`, `medium`, `high`, `xhigh` or `max`",
            );
        }
    };
    check_bundle(prefix, raw.ssl_bundle.as_deref())?;
    Ok(ProviderSettings {
        name: name.to_string(),
        kind,
        model,
        api_key: raw.api_key,
        base_url: url.as_str().trim_end_matches('/').to_string(),
        timeout,
        max_retries,
        max_tokens: raw.max_tokens.or(anthropic.then_some(ANTHROPIC_MAX_TOKENS)),
        max_tokens_field,
        max_response_bytes,
        stream_idle_timeout,
        ssl_bundle: raw.ssl_bundle,
        effort,
        refusal_fallback: raw.refusal_fallback.unwrap_or(true),
    })
}

fn embedding(
    name: &str,
    prefix: &str,
    raw: RawEmbeddings,
) -> Result<EmbeddingSettings, ConfigError> {
    let invalid = |field: &str, message: &str| {
        Err(ConfigError::invalid(format!("{prefix}.{field}"), message))
    };
    let kind = match raw.kind.as_deref() {
        Some("openai") => ProviderKind::OpenAi,
        None => return invalid("kind", "is required"),
        Some(_) => return invalid("kind", "must be `openai`"),
    };
    let model = required_model(prefix, raw.model)?;
    check_key(prefix, raw.api_key.as_ref())?;
    let url = checked_url(prefix, raw.base_url.as_deref().unwrap_or(OPENAI_BASE_URL))?;
    let timeout = checked_timeout(prefix, raw.timeout.unwrap_or(OPENAI_TIMEOUT))?;
    let max_retries = checked_retries(prefix, raw.max_retries)?;
    let max_response_bytes = checked_response_bytes(prefix, raw.max_response_bytes)?;
    check_bundle(prefix, raw.ssl_bundle.as_deref())?;
    let max_batch_size = raw.max_batch_size.unwrap_or(DEFAULT_MAX_BATCH_SIZE);
    if !(1..=MOST_MAX_BATCH_SIZE).contains(&max_batch_size) {
        return invalid("max-batch-size", "must be between 1 and 2048");
    }
    if raw.dimensions == Some(0) {
        return invalid("dimensions", "must be above zero");
    }
    Ok(EmbeddingSettings {
        name: name.to_string(),
        kind,
        model,
        api_key: raw.api_key,
        base_url: url.as_str().trim_end_matches('/').to_string(),
        timeout,
        max_retries,
        max_response_bytes,
        ssl_bundle: raw.ssl_bundle,
        max_batch_size,
        dimensions: raw.dimensions,
    })
}

/// The error of `field` of the provider at `prefix`.
fn invalid(prefix: &str, field: &str, message: &str) -> ConfigError {
    ConfigError::invalid(format!("{prefix}.{field}"), message)
}

fn required_model(prefix: &str, model: Option<String>) -> Result<String, ConfigError> {
    match model {
        Some(model) if !model.trim().is_empty() => Ok(model),
        _ => Err(invalid(
            prefix,
            "model",
            "is required and must not be empty",
        )),
    }
}

fn check_key(prefix: &str, key: Option<&Secret<String>>) -> Result<(), ConfigError> {
    if key.is_some_and(|key| !fits_a_header(key.expose())) {
        let message = "must not be blank and may hold visible ASCII, spaces and tabs only";
        return Err(invalid(prefix, "api-key", message));
    }
    Ok(())
}

fn checked_url(prefix: &str, value: &str) -> Result<Url, ConfigError> {
    base_url(value).map_err(|message| invalid(prefix, "base-url", message))
}

fn checked_timeout(prefix: &str, timeout: Duration) -> Result<Duration, ConfigError> {
    if timeout.is_zero() {
        return Err(invalid(prefix, "timeout", "must be longer than zero"));
    }
    Ok(timeout)
}

fn checked_retries(prefix: &str, retries: Option<u32>) -> Result<u32, ConfigError> {
    let retries = retries.unwrap_or(DEFAULT_MAX_RETRIES);
    if retries > MOST_MAX_RETRIES {
        return Err(invalid(prefix, "max-retries", "must be at most 10"));
    }
    Ok(retries)
}

fn checked_response_bytes(prefix: &str, bytes: Option<usize>) -> Result<usize, ConfigError> {
    let bytes = bytes.unwrap_or(DEFAULT_MAX_RESPONSE_BYTES);
    if bytes == 0 {
        return Err(invalid(prefix, "max-response-bytes", "must be above zero"));
    }
    Ok(bytes)
}

fn check_bundle(prefix: &str, bundle: Option<&str>) -> Result<(), ConfigError> {
    if bundle.is_some_and(|name| name.trim().is_empty()) {
        return Err(invalid(prefix, "ssl-bundle", "must not be empty"));
    }
    Ok(())
}

/// Whether `key` is not blank and is a header value as `http::HeaderValue::from_str` takes it.
pub(crate) fn fits_a_header(key: &str) -> bool {
    !key.trim().is_empty()
        && key
            .bytes()
            .all(|b| b == b'\t' || (b' '..=b'~').contains(&b))
}

/// The checked `base-url`, or why it is refused. The reason never repeats the value.
fn base_url(value: &str) -> Result<Url, &'static str> {
    let url = Url::parse(value).map_err(|_| "must be an absolute `https` or `http` URL")?;
    if !matches!(url.scheme(), "https" | "http") {
        return Err("must be an `https` or `http` URL");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("must not hold user info; set `api-key`");
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("must not hold a query or a fragment");
    }
    if url.scheme() == "http" && !is_loopback(&url) {
        return Err("must use `https`; `http` is only for a loopback host");
    }
    Ok(url)
}

/// Whether the host of `url` is `localhost` or a loopback address, so that `http` is allowed.
/// [`bypasses_proxy`] is not enough for that: some resolvers ask a DNS server for a name below
/// `localhost`.
fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain == "localhost",
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

/// Whether a proxy must not be used for `url`: the host is `localhost` or a name below it, with or
/// without a final dot, or a loopback or unspecified address, also as an IPv4-mapped one.
fn bypasses_proxy(url: &Url) -> bool {
    let address = match url.host() {
        Some(Host::Domain(domain)) => {
            let domain = domain.strip_suffix('.').unwrap_or(domain);
            return domain == "localhost" || domain.ends_with(".localhost");
        }
        Some(Host::Ipv4(address)) => IpAddr::V4(address),
        Some(Host::Ipv6(address)) => IpAddr::V6(address).to_canonical(),
        None => return false,
    };
    address.is_loopback() || address.is_unspecified()
}

/// Every configuration key this crate reads, as `(key, type, default, description)`, in the
/// shape of `oxbloom_ssl::PROPERTIES`. The keys of a named provider are listed with `<name>` in
/// place of its name.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::PROPERTIES;
///
/// let (_, ty, default, _) = PROPERTIES.iter().find(|p| p.0 == "ai.max-retries").unwrap();
/// assert_eq!((*ty, *default), ("u32", Some("2")));
/// assert!(PROPERTIES.iter().any(|p| p.0 == "ai.providers.<name>.kind"));
/// ```
pub const PROPERTIES: &[(&str, &str, Option<&str>, &str)] = &[
    (
        "ai.kind",
        "String",
        None,
        "The protocol of the default provider: `anthropic` or `openai`.",
    ),
    (
        "ai.model",
        "String",
        None,
        "The model of a request that names none.",
    ),
    (
        "ai.api-key",
        "String (secret)",
        None,
        "The API key; required for `anthropic`.",
    ),
    (
        "ai.base-url",
        "String",
        None,
        "The endpoint, by default the public one of the kind; `https`, or `http` to a loopback host.",
    ),
    (
        "ai.timeout",
        "Duration",
        None,
        "The limit of one attempt; 600s for `anthropic`, 120s for `openai`.",
    ),
    (
        "ai.max-retries",
        "u32",
        Some("2"),
        "How often a call is repeated, at most 10.",
    ),
    (
        "ai.max-tokens",
        "u32",
        None,
        "The token limit of a request that sets none, above zero; 16000 for `anthropic`, none for `openai`.",
    ),
    (
        "ai.max-tokens-field",
        "String",
        None,
        "`openai` only: `max_tokens` or `max_completion_tokens`, by default the latter for `api.openai.com`.",
    ),
    (
        "ai.stream-idle-timeout",
        "Duration",
        Some("60s"),
        "The longest wait for the next data of a stream; above zero.",
    ),
    (
        "ai.max-response-bytes",
        "usize",
        Some("8388608"),
        "The size limit of a response body; above zero.",
    ),
    (
        "ai.ssl-bundle",
        "String",
        None,
        "The SSL bundle with the trust roots or client certificate.",
    ),
    (
        "ai.effort",
        "String",
        None,
        "`anthropic` only: `low`, `medium`, `high`, `xhigh` or `max`.",
    ),
    (
        "ai.refusal-fallback",
        "bool",
        Some("true"),
        "`anthropic` only: whether the server may fall back to another model on a refusal.",
    ),
    (
        "ai.providers.<name>.kind",
        "String",
        None,
        "The protocol of a named provider; the name uses `[a-z0-9-]+` and is not `default`.",
    ),
    (
        "ai.providers.<name>.model",
        "String",
        None,
        "The model of a named provider.",
    ),
    (
        "ai.providers.<name>.api-key",
        "String (secret)",
        None,
        "The API key of a named provider; required for `anthropic`.",
    ),
    (
        "ai.providers.<name>.base-url",
        "String",
        None,
        "The endpoint of a named provider; `https`, or `http` to a loopback host.",
    ),
    (
        "ai.providers.<name>.timeout",
        "Duration",
        None,
        "The limit of one attempt of a named provider; 600s or 120s by kind.",
    ),
    (
        "ai.providers.<name>.max-retries",
        "u32",
        Some("2"),
        "How often a call of a named provider is repeated, at most 10.",
    ),
    (
        "ai.providers.<name>.max-tokens",
        "u32",
        None,
        "The token limit of a named provider; 16000 for `anthropic`, none for `openai`.",
    ),
    (
        "ai.providers.<name>.max-tokens-field",
        "String",
        None,
        "`openai` only: the name of the token limit of a named provider.",
    ),
    (
        "ai.providers.<name>.stream-idle-timeout",
        "Duration",
        Some("60s"),
        "The longest wait for the next data of a stream; above zero.",
    ),
    (
        "ai.providers.<name>.max-response-bytes",
        "usize",
        Some("8388608"),
        "The size limit of a response body of a named provider; above zero.",
    ),
    (
        "ai.providers.<name>.ssl-bundle",
        "String",
        None,
        "The SSL bundle of a named provider.",
    ),
    (
        "ai.providers.<name>.effort",
        "String",
        None,
        "`anthropic` only: the effort of a named provider.",
    ),
    (
        "ai.providers.<name>.refusal-fallback",
        "bool",
        Some("true"),
        "`anthropic` only: the refusal fallback of a named provider.",
    ),
    (
        "ai.embeddings.kind",
        "String",
        None,
        "The protocol of the default embedding provider: `openai`.",
    ),
    (
        "ai.embeddings.model",
        "String",
        None,
        "The embedding model of the default embedding provider.",
    ),
    (
        "ai.embeddings.api-key",
        "String (secret)",
        None,
        "The API key of the default embedding provider.",
    ),
    (
        "ai.embeddings.base-url",
        "String",
        None,
        "The endpoint of the default embedding provider; `https`, or `http` to a loopback host.",
    ),
    (
        "ai.embeddings.timeout",
        "Duration",
        Some("120s"),
        "The limit of one attempt of the default embedding provider.",
    ),
    (
        "ai.embeddings.max-retries",
        "u32",
        Some("2"),
        "How often a request of the default embedding provider is repeated, at most 10.",
    ),
    (
        "ai.embeddings.max-response-bytes",
        "usize",
        Some("8388608"),
        "The size limit of one response body of the default embedding provider; above zero.",
    ),
    (
        "ai.embeddings.ssl-bundle",
        "String",
        None,
        "The SSL bundle of the default embedding provider.",
    ),
    (
        "ai.embeddings.max-batch-size",
        "usize",
        Some("32"),
        "The most texts of one request of the default embedding provider, 1 to 2048.",
    ),
    (
        "ai.embeddings.dimensions",
        "u32",
        None,
        "The length of the vectors of the default embedding provider, above zero.",
    ),
    (
        "ai.embeddings.providers.<name>.kind",
        "String",
        None,
        "The protocol of a named embedding provider: `openai`.",
    ),
    (
        "ai.embeddings.providers.<name>.model",
        "String",
        None,
        "The embedding model of a named embedding provider.",
    ),
    (
        "ai.embeddings.providers.<name>.api-key",
        "String (secret)",
        None,
        "The API key of a named embedding provider.",
    ),
    (
        "ai.embeddings.providers.<name>.base-url",
        "String",
        None,
        "The endpoint of a named embedding provider; `https`, or `http` to a loopback host.",
    ),
    (
        "ai.embeddings.providers.<name>.timeout",
        "Duration",
        Some("120s"),
        "The limit of one attempt of a named embedding provider.",
    ),
    (
        "ai.embeddings.providers.<name>.max-retries",
        "u32",
        Some("2"),
        "How often a request of a named embedding provider is repeated, at most 10.",
    ),
    (
        "ai.embeddings.providers.<name>.max-response-bytes",
        "usize",
        Some("8388608"),
        "The size limit of one response body of a named embedding provider; above zero.",
    ),
    (
        "ai.embeddings.providers.<name>.ssl-bundle",
        "String",
        None,
        "The SSL bundle of a named embedding provider.",
    ),
    (
        "ai.embeddings.providers.<name>.max-batch-size",
        "usize",
        Some("32"),
        "The most texts of one request of a named embedding provider, 1 to 2048.",
    ),
    (
        "ai.embeddings.providers.<name>.dimensions",
        "u32",
        None,
        "The length of the vectors of a named embedding provider, above zero.",
    ),
];
