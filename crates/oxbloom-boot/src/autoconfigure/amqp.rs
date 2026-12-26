//! `AmqpAutoConfiguration`: the RabbitMQ publisher of the `amqp.*` keys and, with a `dyn
//! AmqpListeners` bean, the listener container, its declarations and its service.

use std::fmt;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use oxbloom_config::{Config, ConfigError};
use oxbloom_di::{Conditions, Configuration, ContainerBuilder, DiError, component};
use oxbloom_messaging::amqp::{
    AmqpError, AmqpListeners, AmqpSettings, ListenerContainer, RabbitTemplate, TlsMaterial,
    check_settings,
};
use oxbloom_messaging::jobs::Jobs;
#[cfg(feature = "metrics")]
use oxbloom_observability::MeterRegistry;
#[cfg(feature = "ssl")]
use oxbloom_ssl::SslBundles;

use crate::arguments::ApplicationArguments;
use crate::autoconfig::{AutoConfiguration, ConfigRef};
use crate::error::{RunnerError, ServiceError};
use crate::metadata::PropertyMetadata;
use crate::runner::ApplicationRunner;
use crate::service::Service;

/// The key that names the SSL bundle of the connections.
const SSL_BUNDLE: &str = "amqp.ssl-bundle";

/// Registers the RabbitMQ publisher of the `amqp.*` keys and runs the application's AMQP
/// listeners.
///
/// Available with the cargo feature `amqp`. The group runs when the configuration has an `amqp`
/// section (the condition `on_property("amqp")`); the conditions report never shows a value. It
/// registers:
///
/// - the [`AmqpSettings`] of the `amqp.*` keys. An unknown key, a bad value or a missing
///   `amqp.url` fails the build with `DiError::Creation` whose source is the `ConfigError`
///   naming the full key, never the value (the URL is a secret). A URL that is not an AMQP URL,
///   and an `amqp.ssl-bundle` with an `amqp://` URL, fail the build as well, with or without
///   `amqp.connect-on-startup`;
/// - a [`RabbitTemplate`], unless the application registered one. `amqp.ssl-bundle` names a
///   bundle of the `SslBundles` bean (feature `ssl`), which is read once; an unknown name fails
///   the build with an error on that key that lists the available bundle names. Without the
///   feature `ssl` a named bundle is an error on the same key;
/// - a [`Jobs`], unless the application registered one, which enqueues background jobs with
///   the `RabbitTemplate`. It declares the queues of a job type at its first use, so it does
///   not connect before;
/// - a `dyn Service` named `Amqp` in the lowest phase (`i32::MIN`). With
///   `amqp.connect-on-startup` (the default) it connects at start, and a broker that cannot be
///   reached fails the boot. At stop it closes the publisher, after the services of higher
///   phases that may publish have stopped. It does not keep running, so a run-to-completion
///   application ends after its runners;
/// - with a `dyn AmqpListeners` bean (an `#[amqp_listeners]` impl registered with `provides`):
///   - a [`ListenerContainer`] for the listeners of every such bean, unless the application
///     registered one. Two listeners on one queue fail the build;
///     The `#[job_handlers]` impls are such beans, so their job handlers are listeners of it.
///     With the feature `metrics` and a `MeterRegistry` bean, as of
///     `MetricsAutoConfiguration`, the container counts and times the jobs there
///     (`ListenerContainer::with_meters`);
///   - an [`ApplicationRunner`] with the lowest `order`, which declares the queues, exchanges
///     and bindings before the application's runners, so a runner can publish to them on a
///     first deployment (an application runner that also uses the order `i32::MIN` runs before
///     it). A failure stops the boot with `amqp.connect-on-startup`, and is a
///     warning without it;
///   - a `dyn Service` named `AmqpListeners` in the web server's phase (`i32::MAX`) with the
///     highest `order`, so it starts last and stops first. It keeps the application running.
///
/// A [`ListenerContainer`] that the application registers gets the runner and the service too,
/// and `amqp.connect-on-startup` decides for it as well whether a failed declaration stops the
/// boot. The `dyn AmqpListeners` beans are then not collected: that container consumes only for
/// the listeners it was built with. It records job meters only when the application calls
/// `with_meters` itself.
///
/// At stop the listeners wait up to `amqp.shutdown-timeout` for their running handlers. All
/// services share the application's
/// [`shutdown_timeout`](crate::OxbloomApplicationBuilder::shutdown_timeout): when that ends
/// first, boot abandons the stop, the handlers are aborted, their messages come again and the
/// services that stop later are not stopped. Keep `amqp.shutdown-timeout` well below it.
///
/// Every failure report names the key to change and never shows the URL. With the feature
/// `actuator`, `ActuatorAutoConfiguration` adds the health indicator `rabbit`.
///
/// # Examples
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use oxbloom_boot::{
///     AmqpAutoConfiguration, AutoConfiguration, Banner, OxbloomApplication, RunListener,
/// };
/// use oxbloom_config::Config;
/// use oxbloom_di::Container;
/// use oxbloom_messaging::amqp::RabbitTemplate;
/// use oxbloom_messaging::jobs::Jobs;
///
/// /// Whether the publisher exists when the context is ready.
/// #[derive(Clone, Default)]
/// struct Seen(Arc<Mutex<bool>>);
/// impl RunListener for Seen {
///     fn context_ready(&self, c: &Container) {
///         *self.0.lock().unwrap() = c.get::<RabbitTemplate>().is_ok() && c.get::<Jobs>().is_ok();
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
///         .auto_configuration::<AmqpAutoConfiguration>()
///         .run()
/// };
///
/// // Without the check at start, this needs no broker.
/// let seen = Seen::default();
/// run("[amqp]\nurl = \"amqp://broker\"\nconnect-on-startup = false", seen.clone()).await?;
/// assert!(*seen.0.lock().unwrap());
///
/// // A URL that is not an AMQP URL fails the build; the report names the key only.
/// let err = run("[amqp]\nurl = \"http://broker.internal\"", Seen::default()).await.unwrap_err();
/// let report = err.analysis().ok_or("no report")?.to_string();
/// assert!(report.contains("`amqp.url`") && !report.contains("broker.internal"));
///
/// assert!(AmqpAutoConfiguration::properties().iter().any(|p| p.key == "amqp.url"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[component]
pub struct AmqpAutoConfiguration;

impl Configuration for AmqpAutoConfiguration {
    fn register(builder: ContainerBuilder) -> ContainerBuilder {
        builder
            .try_bean(amqp_settings)
            .try_bean(amqp_tls)
            .bean(rabbit_template)
            .on_missing_bean::<RabbitTemplate>()
            .bean(jobs)
            .on_missing_bean::<Jobs>()
            .bean(template_service)
            // The lowest phase starts first and stops last; the order does the same within it.
            .order(i32::MIN)
            .provides(|s: Arc<TemplateService>| -> Arc<dyn Service> { s })
            .try_bean(listener_container)
            .on_missing_bean::<ListenerContainer>()
            .on_bean::<dyn AmqpListeners>()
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

impl AutoConfiguration for AmqpAutoConfiguration {
    /// Runs when the configuration has an `amqp` section.
    fn conditions() -> Conditions {
        Conditions::new().on_property("amqp")
    }

    /// The `SslBundles` bean resolves `amqp.ssl-bundle`; the job meters need the
    /// `MeterRegistry` bean.
    fn after() -> Vec<ConfigRef> {
        [
            #[cfg(feature = "ssl")]
            ConfigRef::of::<super::SslAutoConfiguration>(),
            // The `MeterRegistry` of the job meters.
            #[cfg(feature = "metrics")]
            ConfigRef::of::<super::MetricsAutoConfiguration>(),
        ]
        .into()
    }

    fn properties() -> &'static [PropertyMetadata] {
        static AMQP: OnceLock<Vec<PropertyMetadata>> = OnceLock::new();
        AMQP.get_or_init(|| {
            oxbloom_messaging::amqp::PROPERTIES
                .iter()
                .map(|&(key, ty, default, text)| PropertyMetadata::new(key, ty, default, text))
                .collect()
        })
    }
}

/// The settings of the `amqp` keys; the `ConfigError` stays the typed source.
fn amqp_settings(config: Arc<Config>) -> Result<AmqpSettings, DiError> {
    AmqpSettings::from_config(&config).map_err(DiError::creation_from::<AmqpSettings>)
}

/// The TLS material of `amqp.ssl-bundle`, for the publisher and the listeners.
struct AmqpTls(TlsMaterial);

fn amqp_tls(
    settings: Arc<AmqpSettings>,
    #[cfg(feature = "ssl")] bundles: Option<Arc<SslBundles>>,
) -> Result<AmqpTls, DiError> {
    let tls = match settings.ssl_bundle.as_deref() {
        None => TlsMaterial::default(),
        #[cfg(feature = "ssl")]
        Some(name) => bundle_material(name, bundles.as_deref())?,
        #[cfg(not(feature = "ssl"))]
        Some(name) => bundle_material(name)?,
    };
    // Also without the check at start: a value that can never connect fails the startup.
    check_settings(&settings, &tls)
        .map_err(|error| DiError::creation_from::<AmqpSettings>(AmqpBuildError(error)))?;
    Ok(AmqpTls(tls))
}

/// The material of the bundle `name`, or an error on `amqp.ssl-bundle` that lists the available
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
        .map_err(|error| DiError::creation_from::<TlsMaterial>(AmqpBuildError(error)))
}

/// Without the feature `ssl` there are no bundles: a named one is an error.
#[cfg(not(feature = "ssl"))]
fn bundle_material(_name: &str) -> Result<TlsMaterial, DiError> {
    Err(DiError::creation_from::<TlsMaterial>(ConfigError::invalid(
        SSL_BUNDLE,
        "needs the `ssl` feature of `oxbloom-boot`; available bundles: none",
    )))
}

fn rabbit_template(settings: Arc<AmqpSettings>, tls: Arc<AmqpTls>) -> RabbitTemplate {
    RabbitTemplate::new((*settings).clone(), tls.0.clone())
}

/// Declarations have a connection of their own, on the broker of the `amqp` keys.
fn jobs(template: Arc<RabbitTemplate>, settings: Arc<AmqpSettings>, tls: Arc<AmqpTls>) -> Jobs {
    Jobs::new(template, (*settings).clone(), tls.0.clone())
}

fn template_service(template: Arc<RabbitTemplate>, settings: Arc<AmqpSettings>) -> TemplateService {
    TemplateService {
        template,
        check: settings.connect_on_startup,
    }
}

/// The container over the listeners of every source; it does not connect yet.
fn listener_container(
    settings: Arc<AmqpSettings>,
    tls: Arc<AmqpTls>,
    sources: Vec<Arc<dyn AmqpListeners>>,
    #[cfg(feature = "metrics")] meters: Option<Arc<MeterRegistry>>,
) -> Result<ListenerContainer, DiError> {
    let listeners = sources
        .into_iter()
        .flat_map(|source| source.amqp_listeners())
        .collect();
    let container = ListenerContainer::new((*settings).clone(), tls.0.clone(), listeners)
        .map_err(|error| DiError::creation_from::<ListenerContainer>(AmqpBuildError(error)))?;
    #[cfg(feature = "metrics")]
    let container = match meters {
        Some(meters) => container.with_meters(meters),
        None => container,
    };
    Ok(container)
}

fn declare_runner(container: Arc<ListenerContainer>, settings: Arc<AmqpSettings>) -> DeclareRunner {
    DeclareRunner {
        container,
        required: settings.connect_on_startup,
    }
}

/// A bean could not be built. The `Display` is the fixed text of the [`AmqpError`], which stays
/// the source.
#[derive(Debug)]
pub(crate) struct AmqpBuildError(pub(crate) AmqpError);

impl fmt::Display for AmqpBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for AmqpBuildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// The declarations, the check or the subscriptions at start failed. The `Display` is the fixed
/// text of the [`AmqpError`], which stays the source.
#[derive(Debug)]
pub(crate) struct AmqpStartError(pub(crate) AmqpError);

impl fmt::Display for AmqpStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for AmqpStartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// Checks the publisher at start and closes it at stop.
struct TemplateService {
    template: Arc<RabbitTemplate>,
    /// `amqp.connect-on-startup`.
    check: bool,
}

#[async_trait]
impl Service for TemplateService {
    async fn start(&self) -> Result<(), ServiceError> {
        if self.check {
            self.template
                .check()
                .await
                .map_err(|error| ServiceError::new(AmqpStartError(error)))?;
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
        "Amqp"
    }
}

/// Declares what the listeners need before the application's runners.
struct DeclareRunner {
    container: Arc<ListenerContainer>,
    /// `amqp.connect-on-startup`: whether a failure stops the boot.
    required: bool,
}

#[async_trait]
impl ApplicationRunner for DeclareRunner {
    async fn run(&self, _args: &ApplicationArguments) -> Result<(), RunnerError> {
        match self.container.declare().await {
            Ok(()) => Ok(()),
            Err(error) if self.required => Err(RunnerError::new(AmqpStartError(error))),
            Err(error) => {
                tracing::warn!(
                    target: "oxbloom::amqp",
                    error = %error,
                    "AMQP queues are not declared yet; the listeners declare them when they connect"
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
            .map_err(|error| ServiceError::new(AmqpStartError(error)))
    }

    async fn stop(&self) {
        self.0.stop().await;
    }

    /// The web server's phase; the registration's order puts it after the server.
    fn phase(&self) -> i32 {
        i32::MAX
    }

    fn name(&self) -> &'static str {
        "AmqpListeners"
    }
}
