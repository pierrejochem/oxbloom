//! `AiAutoConfiguration`: the `AiModels` registry of the `ai.*` keys and of the application's
//! `dyn ChatModelSource` beans.

use std::fmt;
use std::sync::{Arc, OnceLock};

use oxbloom_ai::{
    AiModels, AiSettings, BuildError, ChatModel, ChatModelSource, NamedChatModel, ProviderSettings,
    build_model,
};
use oxbloom_config::{Config, ConfigError};
use oxbloom_di::{Conditions, Configuration, ContainerBuilder, DiError, component};
#[cfg(feature = "ssl")]
use oxbloom_ssl::SslBundles;

use crate::autoconfig::{AutoConfiguration, ConfigRef};
use crate::metadata::PropertyMetadata;

/// Registers one [`AiModels`] registry with the providers of the `ai.*` keys and the models of
/// every `dyn ChatModelSource` bean, unless the application registers an `AiModels` of its own
/// (then the `ai` section is not read and the sources are not collected).
///
/// Available with the cargo feature `ai`. That feature brings no adapter: the application
/// depends on `oxbloom-ai` with the feature `openai` or `anthropic` for each `kind` it
/// configures. A `kind` whose feature is off fails the boot with a report on that key.
///
/// It has no conditions. Without an `ai` section the registry holds only the models of the
/// sources, and is empty without those. The container takes one bean per type, so an
/// application with several models of its own returns them from one [`ChatModelSource`], or
/// from sources of different types. A source may supply the model `default` when the keys of
/// `ai` itself are not set. Two models with one name fail the boot.
///
/// Each configured provider has an HTTP client of its own, which follows no redirects and
/// reaches a loopback `base-url` without a proxy. A `dyn HttpClient` bean of the application and
/// the `http.client.*` keys do not apply to it.
///
/// `ai.ssl-bundle` and `ai.providers.<name>.ssl-bundle` name a bundle of the `SslBundles` bean
/// (feature `ssl`), which is read once; an unknown name fails the build with an error on that
/// key that lists the available bundle names. Without the feature `ssl` a named bundle is an
/// error on the same key.
///
/// The providers are not called at start, and there is no health indicator: a check would cost
/// money. Every failure report names the key to change and never shows its value.
///
/// # Examples
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use oxbloom_ai::{
///     AiError, AiModels, ChatModel, ChatModelSource, ChatRequest, ChatResponse, NamedChatModel,
/// };
/// use oxbloom_boot::{
///     AiAutoConfiguration, AutoConfiguration, Banner, OxbloomApplication, RunListener,
///     async_trait,
/// };
/// use oxbloom_config::Config;
/// use oxbloom_di::Container;
///
/// struct Own;
/// #[async_trait]
/// impl ChatModel for Own {
///     async fn chat(&self, _: ChatRequest) -> Result<ChatResponse, AiError> {
///         Err(AiError::Unsupported)
///     }
/// }
///
/// struct OwnModels;
/// impl ChatModelSource for OwnModels {
///     fn chat_models(&self) -> Vec<NamedChatModel> {
///         vec![NamedChatModel::new("own", Arc::new(Own))]
///     }
/// }
///
/// /// The names in the registry when the context is ready.
/// #[derive(Clone, Default)]
/// struct Seen(Arc<Mutex<Vec<String>>>);
/// impl RunListener for Seen {
///     fn context_ready(&self, c: &Container) {
///         let models = c.get::<AiModels>().unwrap();
///         *self.0.lock().unwrap() = models.names().map(str::to_owned).collect();
///     }
/// }
///
/// # tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
/// let seen = Seen::default();
/// OxbloomApplication::builder()
///     .with_config(Config::from_str("")?)
///     .banner(Banner::off())
///     .output(std::io::sink())
///     .listener(seen.clone())
///     .configure(|b| {
///         b.instance(OwnModels)
///             .provides(|s: Arc<OwnModels>| -> Arc<dyn ChatModelSource> { s })
///     })
///     .auto_configuration::<AiAutoConfiguration>()
///     .run()
///     .await?;
/// assert_eq!(*seen.0.lock().unwrap(), ["own"]);
///
/// let keys = AiAutoConfiguration::properties();
/// assert!(keys.iter().any(|p| p.key == "ai.base-url"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[component]
pub struct AiAutoConfiguration;

impl Configuration for AiAutoConfiguration {
    fn register(builder: ContainerBuilder) -> ContainerBuilder {
        builder.try_bean(ai_models).on_missing_bean::<AiModels>()
    }
}

impl AutoConfiguration for AiAutoConfiguration {
    /// None: the sources of the application also count without an `ai` section.
    fn conditions() -> Conditions {
        Conditions::new()
    }

    /// The `SslBundles` bean resolves the `ssl-bundle` keys.
    fn after() -> Vec<ConfigRef> {
        [
            #[cfg(feature = "ssl")]
            ConfigRef::of::<super::SslAutoConfiguration>(),
        ]
        .into()
    }

    fn properties() -> &'static [PropertyMetadata] {
        static AI: OnceLock<Vec<PropertyMetadata>> = OnceLock::new();
        AI.get_or_init(|| {
            oxbloom_ai::PROPERTIES
                .iter()
                .map(|&(key, ty, default, text)| PropertyMetadata::new(key, ty, default, text))
                .collect()
        })
    }
}

/// The registry over the configured providers and the models of every source.
fn ai_models(
    config: Arc<Config>,
    sources: Vec<Arc<dyn ChatModelSource>>,
    #[cfg(feature = "ssl")] bundles: Option<Arc<SslBundles>>,
) -> Result<AiModels, DiError> {
    let settings = AiSettings::from_config(&config).map_err(DiError::creation_from::<AiModels>)?;
    let mut models = Vec::new();
    for provider in settings.providers {
        let name = provider.name.clone();
        #[cfg(feature = "ssl")]
        let model = provider_model(provider, bundles.as_deref())?;
        #[cfg(not(feature = "ssl"))]
        let model = provider_model(provider)?;
        models.push(NamedChatModel::new(name, model));
    }
    models.extend(sources.iter().flat_map(|source| source.chat_models()));
    AiModels::new(models).map_err(DiError::creation_from::<AiModels>)
}

/// The adapter of one configured provider, with the TLS configuration of its `ssl-bundle`.
fn provider_model(
    provider: ProviderSettings,
    #[cfg(feature = "ssl")] bundles: Option<&SslBundles>,
) -> Result<Arc<dyn ChatModel>, DiError> {
    let prefix = provider.config_prefix();
    let tls = match provider.ssl_bundle.as_deref() {
        None => None,
        // The errors list bundle names only, never a file path or file content.
        #[cfg(feature = "ssl")]
        Some(name) => {
            let unusable = |why: &str| {
                let available = crate::web::available(bundles);
                bundle_error(&prefix, format!("{why}; available bundles: {available}"))
            };
            let bundle = bundles
                .and_then(|b| b.get(name).ok())
                .ok_or_else(|| unusable("names an SSL bundle that does not exist"))?;
            let tls = bundle
                .client_config()
                .map_err(|_| unusable("names an SSL bundle whose TLS client cannot be built"))?;
            Some(tls)
        }
        #[cfg(not(feature = "ssl"))]
        Some(_) => {
            return Err(bundle_error(
                &prefix,
                "needs the `ssl` feature of `oxbloom-boot`; available bundles: none",
            ));
        }
    };
    build_model(provider, tls)
        .map_err(|error| DiError::creation_from::<AiModels>(AiBuildError { prefix, error }))
}

fn bundle_error(prefix: &str, message: impl Into<String>) -> DiError {
    DiError::creation_from::<AiModels>(ConfigError::invalid(
        format!("{prefix}.ssl-bundle"),
        message,
    ))
}

/// The adapter of a provider could not be built. The `Display` is the key of the provider with the
/// fixed text of the [`BuildError`], which stays the source.
#[derive(Debug)]
pub(crate) struct AiBuildError {
    /// The configuration key of the provider: `ai` or `ai.providers.<name>`.
    pub(crate) prefix: String,
    pub(crate) error: BuildError,
}

impl fmt::Display for AiBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}`: {}", self.prefix, self.error)
    }
}

impl std::error::Error for AiBuildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}
