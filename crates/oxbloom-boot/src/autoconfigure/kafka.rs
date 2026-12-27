//! `KafkaAutoConfiguration`: the Kafka publisher of the `kafka.*` keys and, with a `dyn
//! KafkaListeners` bean, the listener container, its topics and its service.

use std::fmt;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use oxbloom_config::{Config, ConfigError};
use oxbloom_di::{Conditions, Configuration, ContainerBuilder, DiError, component};
use oxbloom_messaging::kafka::{
    KafkaError, KafkaListeners, KafkaSettings, KafkaTemplate, ListenerContainer, TlsMaterial,
    check_settings,
};
#[cfg(feature = "ssl")]
use oxbloom_ssl::SslBundles;

use crate::arguments::ApplicationArguments;
use crate::autoconfig::{AutoConfiguration, ConfigRef};
use crate::error::{RunnerError, ServiceError};
use crate::metadata::PropertyMetadata;
use crate::runner::ApplicationRunner;
use crate::service::Service;

/// The key that names the SSL bundle of the connections.
const SSL_BUNDLE: &str = "kafka.ssl-bundle";

/// Registers the Kafka publisher of the `kafka.*` keys and runs the application's Kafka
/// listeners.
///
/// Available with the cargo feature `kafka`. The group runs when the configuration has a
/// `kafka` section (the condition `on_property("kafka")`); the conditions report never shows a
/// value. It registers:
///
/// - the [`KafkaSettings`] of the `kafka.*` keys. An unknown key, a bad value or a missing
///   `kafka.bootstrap-servers` fails the build with `DiError::Creation` whose source is the
///   `ConfigError` naming the full key, never a secret;
/// - a [`KafkaTemplate`], unless the application registered one. `kafka.ssl-bundle` names a
///   bundle of the `SslBundles` bean (feature `ssl`), which is read once; an unknown name fails
///   the build with an error on that key that lists the available bundle names. Without the
///   feature `ssl` a named bundle is an error on the same key;
/// - a `dyn Service` named `Kafka` in the lowest phase (`i32::MIN`). With
///   `kafka.connect-on-startup` (the default) it asks the cluster at start, and a cluster that
///   cannot be reached fails the boot. At stop it closes the publisher, after the services of
///   higher phases that may publish have stopped. It does not keep running, so a
///   run-to-completion application ends after its runners;
/// - with a `dyn KafkaListeners` bean (a `#[kafka_listeners]` impl registered with `provides`):
///   - a [`ListenerContainer`] for the listeners of every such bean, unless the application
///     registered one. Two listeners on one topic, listeners without `kafka.group-id` and a
///     topic name that Kafka does not take fail the build;
///   - an [`ApplicationRunner`] with the lowest `order`, which creates the missing topics
///     (`kafka.declare`) before the application's runners, so a runner can publish to them on
///     a first deployment (an application runner that also uses the order `i32::MIN` runs
///     before it). A failure stops the boot with `kafka.connect-on-startup`, and is a warning
///     without it;
///   - a `dyn Service` named `KafkaListeners` in the web server's phase (`i32::MAX`) with the
///     highest `order`, so it starts last and stops first. It keeps the application running.
///     The consumers join their group after the start; until then the health indicator is
///     `Down`.
///
/// A [`ListenerContainer`] that the application registers gets the runner and the service too,
/// and `kafka.connect-on-startup` decides for it as well whether a failure to create the topics
/// stops the boot. The `dyn KafkaListeners` beans are then not collected: that container
/// consumes only for the listeners it was built with.
///
/// At stop the listeners wait up to `kafka.shutdown-timeout` for their running handlers. All
/// services share the application's
/// [`shutdown_timeout`](crate::OxbloomApplicationBuilder::shutdown_timeout): when that ends
/// first, boot abandons the stop, the records that were not committed come again and the
/// services that stop later are not stopped. Keep `kafka.shutdown-timeout` well below it.
///
/// Every failure report names the key to change and never shows a secret. With the feature
/// `actuator`, `ActuatorAutoConfiguration` adds the health indicator `kafka`.
///
/// # Examples
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use oxbloom_boot::{
///     AutoConfiguration, Banner, KafkaAutoConfiguration, OxbloomApplication, RunListener,
/// };
/// use oxbloom_config::Config;
/// use oxbloom_di::Container;
/// use oxbloom_messaging::kafka::KafkaTemplate;
///
/// /// Whether the publisher exists when the context is ready.
/// #[derive(Clone, Default)]
/// struct Seen(Arc<Mutex<bool>>);
/// impl RunListener for Seen {
///     fn context_ready(&self, c: &Container) {
///         *self.0.lock().unwrap() = c.get::<KafkaTemplate>().is_ok();
///     }
/// }
///
/// # tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
/// let run = |toml: &str, seen: Seen| {
///     OxbloomApplication::builder()
///         .with_config(Config::from_str(toml).unwrap())
///         .banner(Banner::off())
///         .output(std::io::sink())
///         .listener(seen)
///         .auto_configuration::<KafkaAutoConfiguration>()
///         .run()
/// };
///
/// // Without the check at start, this needs no cluster.
/// let seen = Seen::default();
/// run(
///     "[kafka]\nbootstrap-servers = \"broker:9092\"\nconnect-on-startup = false",
///     seen.clone(),
/// )
/// .await?;
/// assert!(*seen.0.lock().unwrap());
///
/// // The report of a bad value names the key only.
/// let toml = "[kafka]\nbootstrap-servers = \"broker:9092\"\npublish-timeout = \"0s\"";
/// let err = run(toml, Seen::default()).await.unwrap_err();
/// let report = err.analysis().ok_or("no report")?.to_string();
/// assert!(report.contains("`kafka.publish-timeout`"));
///
/// let keys = KafkaAutoConfiguration::properties();
/// assert!(keys.iter().any(|p| p.key == "kafka.bootstrap-servers"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[component]
pub struct KafkaAutoConfiguration;

impl Configuration for KafkaAutoConfiguration {
    fn register(builder: ContainerBuilder) -> ContainerBuilder {
        builder
            .try_bean(kafka_settings)
            .try_bean(kafka_tls)
            .bean(kafka_template)
            .on_missing_bean::<KafkaTemplate>()
            .bean(template_service)
            // The lowest phase starts first and stops last; the order does the same within it.
            .order(i32::MIN)
            .provides(|s: Arc<TemplateService>| -> Arc<dyn Service> { s })
            .try_bean(listener_container)
            .on_missing_bean::<ListenerContainer>()
            .on_bean::<dyn KafkaListeners>()
            .bean(declare_runner)
            // Before the application's runners.
            .order(i32::MIN)
            .provides(|r: Arc<DeclareRunner>| -> Arc<dyn ApplicationRunner> { r })
            .on_bean::<ListenerContainer>()
            .bean(|container: Arc<ListenerContainer>| ListenerService(container))
            // The web server's phase and the highest order: it starts last and stops first.
            .order(i32::MAX)
            .provides(|s: Arc<ListenerService>| -> Arc<dyn Service> { s })
            .on_bean::<ListenerContainer>()
    }
}

impl AutoConfiguration for KafkaAutoConfiguration {
    /// Runs when the configuration has a `kafka` section.
    fn conditions() -> Conditions {
        Conditions::new().on_property("kafka")
    }

    /// The `SslBundles` bean resolves `kafka.ssl-bundle`.
    fn after() -> Vec<ConfigRef> {
        [
            #[cfg(feature = "ssl")]
            ConfigRef::of::<super::SslAutoConfiguration>(),
        ]
        .into()
    }

    fn properties() -> &'static [PropertyMetadata] {
        static KAFKA: OnceLock<Vec<PropertyMetadata>> = OnceLock::new();
        KAFKA.get_or_init(|| {
            oxbloom_messaging::kafka::PROPERTIES
                .iter()
                .map(|&(key, ty, default, text)| PropertyMetadata::new(key, ty, default, text))
                .collect()
        })
    }
}

/// The settings of the `kafka` keys; the `ConfigError` stays the typed source.
fn kafka_settings(config: Arc<Config>) -> Result<KafkaSettings, DiError> {
    KafkaSettings::from_config(&config).map_err(DiError::creation_from::<KafkaSettings>)
}

/// The TLS material of `kafka.ssl-bundle`, for the publisher and the listeners.
struct KafkaTls(TlsMaterial);

fn kafka_tls(
    settings: Arc<KafkaSettings>,
    #[cfg(feature = "ssl")] bundles: Option<Arc<SslBundles>>,
) -> Result<KafkaTls, DiError> {
    let tls = match settings.ssl_bundle.as_deref() {
        None => TlsMaterial::default(),
        #[cfg(feature = "ssl")]
        Some(name) => bundle_material(name, bundles.as_deref())?,
        #[cfg(not(feature = "ssl"))]
        Some(name) => bundle_material(name)?,
    };
    // Also without the check at start: a value that can never connect fails the startup.
    check_settings(&settings, &tls)
        .map_err(|error| DiError::creation_from::<KafkaSettings>(KafkaBuildError(error)))?;
    Ok(KafkaTls(tls))
}

/// The material of the bundle `name`, or an error on `kafka.ssl-bundle` that lists the available
/// bundle names (never a path or file content).
#[cfg(feature = "ssl")]
fn bundle_material(name: &str, bundles: Option<&SslBundles>) -> Result<TlsMaterial, DiError> {
    let bundle = bundles.and_then(|b| b.get(name).ok()).ok_or_else(|| {
        let available = crate::web::available(bundles);
        DiError::creation_from::<TlsMaterial>(ConfigError::invalid(
            SSL_BUNDLE,
            format!("names an SSL bundle that does not exist; available bundles: {available}"),
        ))
    })?;
    TlsMaterial::from_bundle(&bundle)
        .map_err(|error| DiError::creation_from::<TlsMaterial>(KafkaBuildError(error)))
}

/// Without the feature `ssl` there are no bundles: a named one is an error.
#[cfg(not(feature = "ssl"))]
fn bundle_material(_name: &str) -> Result<TlsMaterial, DiError> {
    Err(DiError::creation_from::<TlsMaterial>(ConfigError::invalid(
        SSL_BUNDLE,
        "needs the `ssl` feature of `oxbloom-boot`; available bundles: none",
    )))
}

fn kafka_template(settings: Arc<KafkaSettings>, tls: Arc<KafkaTls>) -> KafkaTemplate {
    KafkaTemplate::new((*settings).clone(), tls.0.clone())
}

fn template_service(template: Arc<KafkaTemplate>, settings: Arc<KafkaSettings>) -> TemplateService {
    TemplateService {
        template,
        check: settings.connect_on_startup,
    }
}

/// The container over the listeners of every source; it does not connect yet.
fn listener_container(
    settings: Arc<KafkaSettings>,
    tls: Arc<KafkaTls>,
    sources: Vec<Arc<dyn KafkaListeners>>,
) -> Result<ListenerContainer, DiError> {
    let listeners = sources
        .into_iter()
        .flat_map(|source| source.kafka_listeners())
        .collect();
    ListenerContainer::new((*settings).clone(), tls.0.clone(), listeners)
        .map_err(|error| DiError::creation_from::<ListenerContainer>(KafkaBuildError(error)))
}

fn declare_runner(
    container: Arc<ListenerContainer>,
    settings: Arc<KafkaSettings>,
) -> DeclareRunner {
    DeclareRunner {
        container,
        required: settings.connect_on_startup,
    }
}

/// A bean could not be built. The `Display` is the fixed text of the [`KafkaError`], which stays
/// the source.
#[derive(Debug)]
pub(crate) struct KafkaBuildError(pub(crate) KafkaError);

impl fmt::Display for KafkaBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for KafkaBuildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// The topics, the check or the consumers at start failed. The `Display` is the fixed text of
/// the [`KafkaError`], which stays the source.
#[derive(Debug)]
pub(crate) struct KafkaStartError(pub(crate) KafkaError);

impl fmt::Display for KafkaStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for KafkaStartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// Checks the publisher at start and closes it at stop.
struct TemplateService {
    template: Arc<KafkaTemplate>,
    /// `kafka.connect-on-startup`.
    check: bool,
}

#[async_trait]
impl Service for TemplateService {
    async fn start(&self) -> Result<(), ServiceError> {
        if self.check {
            self.template
                .check()
                .await
                .map_err(|error| ServiceError::new(KafkaStartError(error)))?;
        }
        Ok(())
    }

    /// The last to stop: the publisher connects again when published to after this.
    async fn stop(&self) {
        self.template.close().await;
    }

    /// `false`: an application whose runners do the work ends after them.
    fn keeps_running(&self) -> bool {
        false
    }

    fn phase(&self) -> i32 {
        i32::MIN
    }

    fn name(&self) -> &'static str {
        "Kafka"
    }
}

/// Creates the topics of the listeners before the application's runners.
struct DeclareRunner {
    container: Arc<ListenerContainer>,
    /// `kafka.connect-on-startup`: whether a failure stops the boot.
    required: bool,
}

#[async_trait]
impl ApplicationRunner for DeclareRunner {
    async fn run(&self, _args: &ApplicationArguments) -> Result<(), RunnerError> {
        match self.container.declare().await {
            Ok(()) => Ok(()),
            Err(error) if self.required => Err(RunnerError::new(KafkaStartError(error))),
            Err(error) => {
                tracing::warn!(
                    target: "oxbloom::kafka",
                    error = %error,
                    "Kafka topics are not created yet; the listeners try again"
                );
                Ok(())
            }
        }
    }
}

/// Starts and stops the listeners.
struct ListenerService(Arc<ListenerContainer>);

#[async_trait]
impl Service for ListenerService {
    async fn start(&self) -> Result<(), ServiceError> {
        self.0
            .start()
            .await
            .map_err(|error| ServiceError::new(KafkaStartError(error)))
    }

    async fn stop(&self) {
        self.0.stop().await;
    }

    /// The web server's phase; the registration's order puts it after the server.
    fn phase(&self) -> i32 {
        i32::MAX
    }

    fn name(&self) -> &'static str {
        "KafkaListeners"
    }
}
