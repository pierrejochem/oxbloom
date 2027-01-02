//! Builds the adapter of a configured provider.

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use crate::{ChatModel, EmbeddingModel, EmbeddingSettings, ProviderSettings};

/// Why [`build_model`] gave no model. It holds no configured value.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::BuildError;
///
/// assert!(BuildError::FeatureOff.to_string().contains("feature"));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BuildError {
    /// The cargo feature of the provider's `kind` is off.
    FeatureOff,
    /// The client of the provider cannot be built from the settings.
    Client,
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::FeatureOff => "the cargo feature of this kind of AI provider is off",
            Self::Client => "the client of the AI provider cannot be built",
        })
    }
}

impl Error for BuildError {}

/// The adapter for the `kind` of `settings`, with a client of its own. `tls` holds the trust
/// roots and client certificate of the `ssl-bundle`; without it the platform verifier is used.
///
/// # Errors
///
/// Fails with [`BuildError::FeatureOff`] if the crate was built without the feature `openai` or
/// `anthropic` that the kind needs, and with [`BuildError::Client`] if the client cannot be
/// built.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::{AiSettings, BuildError, build_model};
/// use oxbloom_config::Config;
///
/// let config = Config::from_str("[ai]\nkind = \"openai\"\nmodel = \"m\"")?;
/// let mut settings = AiSettings::from_config(&config)?;
/// match build_model(settings.providers.remove(0), None) {
///     Ok(model) => assert_eq!(model.model(), Some("m")),
///     Err(error) => assert_eq!(error, BuildError::FeatureOff),
/// }
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[cfg_attr(
    not(any(feature = "openai", feature = "anthropic")),
    allow(unused_variables)
)]
pub fn build_model(
    settings: ProviderSettings,
    tls: Option<Arc<rustls::ClientConfig>>,
) -> Result<Arc<dyn ChatModel>, BuildError> {
    match settings.kind {
        #[cfg(feature = "openai")]
        crate::ProviderKind::OpenAi => crate::OpenAiModel::new(settings, tls)
            .map(|model| Arc::new(model) as Arc<dyn ChatModel>)
            .map_err(|_| BuildError::Client),
        #[cfg(feature = "anthropic")]
        crate::ProviderKind::Anthropic => crate::AnthropicModel::new(settings, tls)
            .map(|model| Arc::new(model) as Arc<dyn ChatModel>)
            .map_err(|_| BuildError::Client),
        #[cfg(not(all(feature = "openai", feature = "anthropic")))]
        _ => Err(BuildError::FeatureOff),
    }
}

/// The embedding adapter of `settings`, with a client of its own, as [`build_model`] does for
/// chat.
///
/// # Errors
///
/// Fails with [`BuildError::FeatureOff`] if the crate was built without the feature `openai`,
/// and with [`BuildError::Client`] if the client cannot be built.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::{AiSettings, BuildError, build_embedding_model};
/// use oxbloom_config::Config;
///
/// let config = Config::from_str("[ai.embeddings]\nkind = \"openai\"\nmodel = \"m\"")?;
/// let mut settings = AiSettings::from_config(&config)?;
/// match build_embedding_model(settings.embeddings.remove(0), None) {
///     Ok(model) => assert_eq!(model.model(), Some("m")),
///     Err(error) => assert_eq!(error, BuildError::FeatureOff),
/// }
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
#[cfg_attr(not(feature = "openai"), allow(unused_variables))]
pub fn build_embedding_model(
    settings: EmbeddingSettings,
    tls: Option<Arc<rustls::ClientConfig>>,
) -> Result<Arc<dyn EmbeddingModel>, BuildError> {
    #[cfg(feature = "openai")]
    return crate::OpenAiEmbeddings::new(settings, tls)
        .map(|model| Arc::new(model) as Arc<dyn EmbeddingModel>)
        .map_err(|_| BuildError::Client);
    #[cfg(not(feature = "openai"))]
    Err(BuildError::FeatureOff)
}
