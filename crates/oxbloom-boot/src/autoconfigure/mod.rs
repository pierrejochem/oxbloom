//! The auto-configurations that ship with boot, and the list an application passes to
//! [`OxbloomApplicationBuilder::auto_configurations`](crate::OxbloomApplicationBuilder::auto_configurations).
//!
//! Each one backs off when the application registers its own bean of the type it provides,
//! and its contributor beans ([`SecurityCustomizer`] with `security`; `dyn Controller` and
//! `dyn Filter` with `web`) are collected from the container. With `ssl`, the web server
//! receives the `SslBundles` bean for `server.ssl.bundle`.

#[cfg(feature = "actuator")]
mod actuator;
#[cfg(feature = "ai")]
mod ai;
#[cfg(feature = "amqp")]
mod amqp;
#[cfg(feature = "cache")]
mod cache;
#[cfg(any(
    feature = "data-postgres",
    feature = "data-mysql",
    feature = "data-sqlite"
))]
mod data;
#[cfg(feature = "http-client")]
mod http_client;
#[cfg(feature = "security")]
mod jwt;
#[cfg(feature = "kafka")]
mod kafka;
#[cfg(feature = "metrics")]
mod metrics;
#[cfg(feature = "oauth2")]
mod oauth2;
#[cfg(feature = "oauth2")]
mod oauth2_client;
#[cfg(feature = "otlp")]
mod otlp;
#[cfg(feature = "security")]
mod password;
#[cfg(feature = "redis")]
mod redis;
#[cfg(feature = "web")]
mod request_log;
#[cfg(feature = "security")]
mod security;
#[cfg(feature = "web")]
mod server;
#[cfg(feature = "security")]
mod session;
#[cfg(feature = "ssl")]
mod ssl;
#[cfg(feature = "tasks")]
mod tasks;
#[cfg(feature = "tracing")]
mod trace;

#[cfg(feature = "actuator")]
pub use actuator::ActuatorAutoConfiguration;
#[cfg(feature = "ai")]
pub use ai::AiAutoConfiguration;
#[cfg(feature = "ai")]
pub(crate) use ai::AiBuildError;
#[cfg(feature = "amqp")]
pub use amqp::AmqpAutoConfiguration;
#[cfg(feature = "amqp")]
pub(crate) use amqp::{AmqpBuildError, AmqpStartError};
#[cfg(feature = "cache")]
pub use cache::CacheAutoConfiguration;
#[cfg(all(
    feature = "data-migrate",
    any(
        feature = "data-postgres",
        feature = "data-mysql",
        feature = "data-sqlite"
    )
))]
pub(crate) use data::DataMigrationFailed;
#[cfg(all(
    not(feature = "data-migrate"),
    any(
        feature = "data-postgres",
        feature = "data-mysql",
        feature = "data-sqlite"
    )
))]
pub(crate) use data::MigrationsNeedFeature;
#[cfg(any(
    feature = "data-postgres",
    feature = "data-mysql",
    feature = "data-sqlite"
))]
pub use data::{DataAutoConfiguration, DataService};
#[cfg(any(
    feature = "data-postgres",
    feature = "data-mysql",
    feature = "data-sqlite"
))]
pub(crate) use data::{DataUnreachable, SourceBuildError};
#[cfg(feature = "http-client")]
pub use http_client::HttpClientAutoConfiguration;
#[cfg(feature = "security")]
pub use jwt::JwtDecoderAutoConfiguration;
#[cfg(feature = "kafka")]
pub use kafka::KafkaAutoConfiguration;
#[cfg(feature = "kafka")]
pub(crate) use kafka::{KafkaBuildError, KafkaStartError};
#[cfg(feature = "metrics")]
pub use metrics::MetricsAutoConfiguration;
#[cfg(feature = "oauth2")]
pub(crate) use oauth2::{
    BASE_URL as OAUTH2_BASE_URL, FAILURE_URL as OAUTH2_FAILURE_URL, OAuth2LoginError,
};
#[cfg(feature = "oauth2")]
pub use oauth2_client::OAuth2ClientAutoConfiguration;
#[cfg(feature = "otlp")]
pub use otlp::OtlpExporterService;
#[cfg(feature = "security")]
pub use password::PasswordEncoderAutoConfiguration;
#[cfg(feature = "redis")]
pub use redis::RedisAutoConfiguration;
#[cfg(feature = "redis")]
pub(crate) use redis::{RedisBuildError, RedisUnreachable};
#[cfg(feature = "web")]
pub use request_log::RequestLogAutoConfiguration;
#[cfg(feature = "security")]
pub(crate) use security::{RememberMeError, SessionManagementError};
#[cfg(feature = "security")]
pub use security::{SecurityAutoConfiguration, SecurityCustomizer};
#[cfg(feature = "web")]
pub use server::WebServerAutoConfiguration;
#[cfg(feature = "security")]
pub use session::SessionAutoConfiguration;
#[cfg(feature = "ssl")]
pub use ssl::SslAutoConfiguration;
#[cfg(feature = "tasks")]
pub use tasks::{RetryAutoConfiguration, SchedulerService, TasksAutoConfiguration};
#[cfg(feature = "tracing")]
pub use trace::TracingAutoConfiguration;

use crate::autoconfig::AutoConfigurations;

/// The auto-configurations of the enabled features, in order: with `security`,
/// `JwtDecoderAutoConfiguration`, `PasswordEncoderAutoConfiguration`,
/// `SessionAutoConfiguration` and then `SecurityAutoConfiguration`; with `ssl`,
/// `SslAutoConfiguration`; with `metrics`, `MetricsAutoConfiguration`; with `tracing`, `TracingAutoConfiguration`; with `actuator`,
/// `ActuatorAutoConfiguration`; with `web`,
/// `RequestLogAutoConfiguration` and then `WebServerAutoConfiguration` (after the others when
/// several features are on); with `tasks`, `TasksAutoConfiguration` and then
/// `RetryAutoConfiguration`; with `http-client`, `HttpClientAutoConfiguration`; with `ai`,
/// `AiAutoConfiguration`; with `oauth2`,
/// `OAuth2ClientAutoConfiguration`; with any of `data-postgres`, `data-mysql` and
/// `data-sqlite`, `DataAutoConfiguration`; with `redis`, `RedisAutoConfiguration`; with `cache`,
/// `CacheAutoConfiguration`; with `amqp`, `AmqpAutoConfiguration`; with `kafka`,
/// `KafkaAutoConfiguration` last. Remove
/// one with [`exclude`](crate::OxbloomApplicationBuilder::exclude).
///
/// # Examples
///
/// ```
/// use oxbloom_boot::{Banner, OxbloomApplication, OxbloomApplicationBuilder, auto_configurations};
/// use oxbloom_config::Config;
///
/// // `security` adds four auto-configurations, `ssl` one, `metrics` one, `tracing` one, `actuator` one, `web`
/// // two, `tasks` two, `http-client` one, `ai` one, `oauth2` one, the `data-*` features one together, `redis`
/// // one, `cache` one, `amqp` one and `kafka` one.
/// let expected = 4 * usize::from(cfg!(feature = "security"))
///     + usize::from(cfg!(feature = "ssl"))
///     + usize::from(cfg!(feature = "metrics"))
///     + usize::from(cfg!(feature = "tracing"))
///     + usize::from(cfg!(feature = "actuator"))
///     + 2 * usize::from(cfg!(feature = "web"))
///     + 2 * usize::from(cfg!(feature = "tasks"))
///     + usize::from(cfg!(feature = "http-client"))
///     + usize::from(cfg!(feature = "ai"))
///     + usize::from(cfg!(feature = "oauth2"))
///     + usize::from(cfg!(any(
///         feature = "data-postgres",
///         feature = "data-mysql",
///         feature = "data-sqlite"
///     )))
///     + usize::from(cfg!(feature = "redis"))
///     + usize::from(cfg!(feature = "cache"))
///     + usize::from(cfg!(feature = "amqp"))
///     + usize::from(cfg!(feature = "kafka"));
/// assert_eq!(auto_configurations().len(), expected);
///
/// # tokio::runtime::Builder::new_current_thread().build()?.block_on(async {
/// // No `security.jwt` or `security.session` section and no controller: the JWT decoder, the
/// // session filter and the web server are skipped, the default chain (every request must be authenticated) is registered. The
/// // actuator joins only an application with a controller of its own, so it is skipped too.
/// OxbloomApplication::builder()
///     .with_config(Config::from_str("")?)
///     .banner(Banner::off())
///     .output(std::io::sink())
///     .auto_configurations(auto_configurations())
///     .run()
///     .await?;
///
/// // The metadata lists the keys of each auto-configuration unless it is excluded.
/// let keys = |b: OxbloomApplicationBuilder, prefix: &str| {
///     b.property_metadata().iter().filter(|p| p.key.starts_with(prefix)).count()
/// };
/// let all = || OxbloomApplication::builder().auto_configurations(auto_configurations());
/// #[cfg(feature = "security")]
/// {
///     use oxbloom_boot::{
///         JwtDecoderAutoConfiguration, PasswordEncoderAutoConfiguration, SecurityAutoConfiguration,
///         SessionAutoConfiguration,
///     };
///     assert_eq!(keys(all(), "security.jwt."), 8);
///     assert_eq!(keys(all().exclude::<JwtDecoderAutoConfiguration>(), "security.jwt."), 0);
///     // 8 `security.jwt` keys, 4 `security.password` keys, 2 `security.http-basic` keys,
///     // 4 `security.users` keys, 12 `security.session` keys, 10 `security.form-login` keys,
///     // 4 `security.csrf` keys, 9 `security.headers` keys and 6 `security.remember-me` keys
///     // (the last four listed by `SecurityAutoConfiguration`, so excluding it hides them).
///     // The `oauth2` feature adds 15 `security.oauth2` keys to the same list.
///     let oauth2 = if cfg!(feature = "oauth2") { 15 } else { 0 };
///     assert_eq!(keys(all(), "security."), 59 + oauth2);
///     assert_eq!(keys(all().exclude::<PasswordEncoderAutoConfiguration>(), "security."), 49 + oauth2);
///     assert_eq!(keys(all(), "security.session."), 12);
///     assert_eq!(keys(all().exclude::<SessionAutoConfiguration>(), "security."), 47 + oauth2);
///     assert_eq!(keys(all(), "security.form-login."), 10);
///     assert_eq!(keys(all().exclude::<SecurityAutoConfiguration>(), "security.form-login."), 0);
///     assert_eq!(keys(all(), "security.csrf."), 4);
///     assert_eq!(keys(all().exclude::<SecurityAutoConfiguration>(), "security.csrf."), 0);
///     assert_eq!(keys(all(), "security.headers."), 9);
///     assert_eq!(keys(all().exclude::<SecurityAutoConfiguration>(), "security.headers."), 0);
///     assert_eq!(keys(all(), "security.remember-me."), 6);
///     assert_eq!(keys(all().exclude::<SecurityAutoConfiguration>(), "security.remember-me."), 0);
/// }
/// #[cfg(feature = "web")]
/// {
///     use oxbloom_boot::{RequestLogAutoConfiguration, WebServerAutoConfiguration};
///     assert_eq!(keys(all(), "logging.request."), 3);
///     assert_eq!(keys(all().exclude::<RequestLogAutoConfiguration>(), "logging.request."), 0);
///     // 25 keys of the web server, and `server.ssl.bundle` from `boot_properties()`.
///     assert_eq!(keys(all(), "server."), 26);
///     assert_eq!(keys(all().exclude::<WebServerAutoConfiguration>(), "server."), 1);
/// }
/// #[cfg(feature = "ssl")]
/// {
///     use oxbloom_boot::SslAutoConfiguration;
///     assert_eq!(keys(all(), "ssl."), oxbloom_ssl::PROPERTIES.len());
///     assert_eq!(keys(all().exclude::<SslAutoConfiguration>(), "ssl."), 0);
/// }
/// #[cfg(feature = "actuator")]
/// {
///     use oxbloom_boot::ActuatorAutoConfiguration;
///     // `metrics` adds the endpoint switches `management.endpoint.metrics.enabled` and
///     // `management.endpoint.prometheus.enabled` to the actuator's 9 keys, and the 5
///     // `management.metrics` keys of `MetricsAutoConfiguration`.
///     let (actuator, metrics) = if cfg!(feature = "metrics") { (11, 5) } else { (9, 0) };
///     // `tracing` adds the 2 `management.tracing` keys of `TracingAutoConfiguration`, and
///     // `otlp` the 8 `management.tracing.otlp` keys to the same list.
///     let tracing = if cfg!(feature = "otlp") {
///         10
///     } else if cfg!(feature = "tracing") {
///         2
///     } else {
///         0
///     };
///     assert_eq!(keys(all(), "management."), actuator + metrics + tracing);
///     assert_eq!(
///         keys(all().exclude::<ActuatorAutoConfiguration>(), "management."),
///         metrics + tracing
///     );
/// }
/// #[cfg(feature = "metrics")]
/// {
///     use oxbloom_boot::MetricsAutoConfiguration;
///     assert_eq!(keys(all(), "management.metrics."), 5);
///     assert_eq!(keys(all().exclude::<MetricsAutoConfiguration>(), "management.metrics."), 0);
/// }
/// #[cfg(feature = "tracing")]
/// {
///     use oxbloom_boot::TracingAutoConfiguration;
///     let otlp = if cfg!(feature = "otlp") { 8 } else { 0 };
///     assert_eq!(keys(all(), "management.tracing."), 2 + otlp);
///     assert_eq!(keys(all(), "management.tracing.otlp."), otlp);
///     assert_eq!(keys(all().exclude::<TracingAutoConfiguration>(), "management.tracing."), 0);
/// }
/// #[cfg(feature = "tasks")]
/// {
///     use oxbloom_boot::{RetryAutoConfiguration, TasksAutoConfiguration};
///     // 5 `tasks.scheduling` keys and 6 `tasks.retry` keys.
///     assert_eq!(keys(all(), "tasks."), 11);
///     assert_eq!(keys(all().exclude::<TasksAutoConfiguration>(), "tasks."), 6);
///     assert_eq!(keys(all().exclude::<RetryAutoConfiguration>(), "tasks."), 5);
/// }
/// #[cfg(feature = "http-client")]
/// {
///     use oxbloom_boot::HttpClientAutoConfiguration;
///     assert_eq!(keys(all(), "http.client."), 12);
///     assert_eq!(keys(all().exclude::<HttpClientAutoConfiguration>(), "http.client."), 0);
/// }
/// #[cfg(any(feature = "data-postgres", feature = "data-mysql", feature = "data-sqlite"))]
/// {
///     use oxbloom_boot::DataAutoConfiguration;
///     assert_eq!(keys(all(), "data."), oxbloom_data::PROPERTIES.len());
///     assert_eq!(keys(all().exclude::<DataAutoConfiguration>(), "data."), 0);
/// }
/// #[cfg(feature = "redis")]
/// {
///     use oxbloom_boot::RedisAutoConfiguration;
///     assert_eq!(keys(all(), "redis."), oxbloom_redis::PROPERTIES.len());
///     assert_eq!(keys(all().exclude::<RedisAutoConfiguration>(), "redis."), 0);
/// }
/// #[cfg(feature = "cache")]
/// {
///     use oxbloom_boot::CacheAutoConfiguration;
///     assert_eq!(keys(all(), "cache."), oxbloom_cache::PROPERTIES.len());
///     assert_eq!(keys(all().exclude::<CacheAutoConfiguration>(), "cache."), 0);
/// }
/// #[cfg(feature = "amqp")]
/// {
///     use oxbloom_boot::AmqpAutoConfiguration;
///     assert_eq!(keys(all(), "amqp."), oxbloom_messaging::amqp::PROPERTIES.len());
///     assert_eq!(keys(all().exclude::<AmqpAutoConfiguration>(), "amqp."), 0);
/// }
/// #[cfg(feature = "ai")]
/// {
///     use oxbloom_boot::AiAutoConfiguration;
///     assert_eq!(keys(all(), "ai."), oxbloom_ai::PROPERTIES.len());
///     assert_eq!(keys(all().exclude::<AiAutoConfiguration>(), "ai."), 0);
/// }
/// #[cfg(feature = "kafka")]
/// {
///     use oxbloom_boot::KafkaAutoConfiguration;
///     assert_eq!(keys(all(), "kafka."), oxbloom_messaging::kafka::PROPERTIES.len());
///     assert_eq!(keys(all().exclude::<KafkaAutoConfiguration>(), "kafka."), 0);
/// }
/// # let _ = (keys, all);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn auto_configurations() -> AutoConfigurations {
    let list = AutoConfigurations::new();
    #[cfg(feature = "security")]
    let list = list
        .add::<JwtDecoderAutoConfiguration>()
        .add::<PasswordEncoderAutoConfiguration>()
        .add::<SessionAutoConfiguration>()
        .add::<SecurityAutoConfiguration>();
    #[cfg(feature = "ssl")]
    let list = list.add::<SslAutoConfiguration>();
    #[cfg(feature = "metrics")]
    let list = list.add::<MetricsAutoConfiguration>();
    #[cfg(feature = "tracing")]
    let list = list.add::<TracingAutoConfiguration>();
    #[cfg(feature = "actuator")]
    let list = list.add::<ActuatorAutoConfiguration>();
    #[cfg(feature = "web")]
    let list = list
        .add::<RequestLogAutoConfiguration>()
        .add::<WebServerAutoConfiguration>();
    #[cfg(feature = "tasks")]
    let list = list
        .add::<TasksAutoConfiguration>()
        .add::<RetryAutoConfiguration>();
    #[cfg(feature = "http-client")]
    let list = list.add::<HttpClientAutoConfiguration>();
    #[cfg(feature = "ai")]
    let list = list.add::<AiAutoConfiguration>();
    #[cfg(feature = "oauth2")]
    let list = list.add::<OAuth2ClientAutoConfiguration>();
    #[cfg(any(
        feature = "data-postgres",
        feature = "data-mysql",
        feature = "data-sqlite"
    ))]
    let list = list.add::<DataAutoConfiguration>();
    #[cfg(feature = "redis")]
    let list = list.add::<RedisAutoConfiguration>();
    #[cfg(feature = "cache")]
    let list = list.add::<CacheAutoConfiguration>();
    // After the web server: among the services of its phase, the listeners then stop first.
    #[cfg(feature = "amqp")]
    let list = list.add::<AmqpAutoConfiguration>();
    #[cfg(feature = "kafka")]
    let list = list.add::<KafkaAutoConfiguration>();
    list
}
