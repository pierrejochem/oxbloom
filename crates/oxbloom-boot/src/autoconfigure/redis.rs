//! `RedisAutoConfiguration`: the Redis connection of the `redis.*` keys, the service that checks
//! it at start and, with `session-redis`, the Redis session store.

use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use oxbloom_config::{Config, ConfigError};
use oxbloom_di::{Conditions, Configuration, ContainerBuilder, DiError, component};
use oxbloom_redis::{RedisClient, RedisConnection, RedisError, RedisSettings, TlsMaterial};
#[cfg(feature = "ssl")]
use oxbloom_ssl::SslBundles;

use crate::autoconfig::{AutoConfiguration, ConfigRef};
use crate::error::ServiceError;
use crate::metadata::PropertyMetadata;
use crate::service::Service;

/// The key that names the SSL bundle of the connection.
const SSL_BUNDLE: &str = "redis.ssl-bundle";

/// Registers the Redis connection of the `redis.*` keys and checks it while the application
/// starts.
///
/// Available with the cargo feature `redis`. The group runs when the configuration has a `redis`
/// section (the condition `on_property("redis")`); the conditions report never shows a value. It
/// registers:
///
/// - the [`RedisSettings`] of the `redis.*` keys. An unknown key, a bad value or a missing
///   `redis.url` fails the build with `DiError::Creation` whose source is the `ConfigError`
///   naming the full key, never the value (the URL is a secret);
/// - the [`RedisClient`] built from them. `redis.ssl-bundle` names a bundle of the `SslBundles`
///   bean (feature `ssl`), which is read once, so a reload is not followed; an unknown name fails
///   the build with an error on that key that lists the available bundle names. Without the
///   feature `ssl` a named bundle is an error on the same key;
/// - the client's [`RedisConnection`], for the application's own commands, unless the application
///   registered a `RedisConnection` bean itself. The check at start, the health indicator and the
///   session store all use this bean, so an application bean replaces the connection everywhere.
///   `redis.url` stays required;
/// - a `dyn Service` in the lowest phase (`i32::MIN`), so it starts before the services of
///   higher phases. With `redis.connect-on-startup` (the default) it sends `PING` and waits at
///   most `redis.connect-timeout`, connecting included, and at most `redis.command-timeout` for
///   the reply; a server that does not answer fails the boot with a report that names `redis.url` and never
///   shows the URL. Otherwise the connection is made on first use. The service does not keep
///   running, so a run-to-completion application ends after its runners;
/// - with the feature `session-redis`, the `RedisSessionStore` as the `dyn SessionStore` bean, with
///   the key prefix `redis.session.key-prefix`, unless the application registered a `dyn
///   SessionStore` bean itself. It is registered only when `security.session.store` is `memory`
///   (the default); `cookie` needs no store. `SessionAutoConfiguration` uses it when the
///   `security.session` table exists. The store cannot list the sessions of a user, so
///   `security.session.max-sessions-per-user` fails the startup with it.
///
/// The connection closes when the container is dropped after shutdown. With the feature
/// `actuator`, `ActuatorAutoConfiguration` adds the health indicator `redis`.
///
/// # Examples
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use oxbloom_boot::{
///     AutoConfiguration, Banner, OxbloomApplication, RedisAutoConfiguration, RunListener,
/// };
/// use oxbloom_config::Config;
/// use oxbloom_di::Container;
/// use oxbloom_redis::RedisConnection;
///
/// /// Whether the connection bean exists when the context is ready.
/// #[derive(Clone, Default)]
/// struct Seen(Arc<Mutex<bool>>);
/// impl RunListener for Seen {
///     fn context_ready(&self, c: &Container) {
///         *self.0.lock().unwrap() = c.get::<RedisConnection>().is_ok();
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
///         .auto_configuration::<RedisAutoConfiguration>()
///         .run()
/// };
///
/// // Without the check at start, this needs no server.
/// let seen = Seen::default();
/// run("[redis]\nurl = \"redis://cache\"\nconnect-on-startup = false", seen.clone()).await?;
/// assert!(*seen.0.lock().unwrap());
///
/// // A URL that is not a Redis URL fails the build; the report names the key only.
/// let err = run("[redis]\nurl = \"http://cache.internal\"", Seen::default()).await.unwrap_err();
/// let report = err.analysis().ok_or("no report")?.to_string();
/// assert!(report.contains("`redis.url`") && !report.contains("cache.internal"));
///
/// assert!(RedisAutoConfiguration::properties().iter().any(|p| p.key == "redis.url"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[component]
pub struct RedisAutoConfiguration;

impl Configuration for RedisAutoConfiguration {
    fn register(builder: ContainerBuilder) -> ContainerBuilder {
        let builder = builder
            .try_bean(redis_settings)
            .try_bean(redis_client)
            .bean(|client: Arc<RedisClient>| client.connection())
            // The application's own connection wins.
            .on_missing_bean::<RedisConnection>()
            .bean(redis_service)
            // The lowest phase starts first; the order keeps it first within that phase.
            .order(i32::MIN)
            .provides(|s: Arc<RedisService>| -> Arc<dyn Service> { s });
        #[cfg(feature = "session-redis")]
        let builder = builder
            .bean(session_store)
            .provides(
                |s: Arc<oxbloom_redis::RedisSessionStore>| -> Arc<dyn oxbloom_security::SessionStore> {
                    s
                },
            )
            .on_missing_bean::<dyn oxbloom_security::SessionStore>()
            .on_property_value_or_missing("security.session.store", "memory");
        builder
    }
}

impl AutoConfiguration for RedisAutoConfiguration {
    /// Runs when the configuration has a `redis` section.
    fn conditions() -> Conditions {
        Conditions::new().on_property("redis")
    }

    /// The `SslBundles` bean resolves `redis.ssl-bundle`.
    fn after() -> Vec<ConfigRef> {
        [
            #[cfg(feature = "ssl")]
            ConfigRef::of::<super::SslAutoConfiguration>(),
        ]
        .into()
    }

    /// The session filter takes the `dyn SessionStore` bean.
    fn before() -> Vec<ConfigRef> {
        [
            #[cfg(feature = "session-redis")]
            ConfigRef::of::<super::SessionAutoConfiguration>(),
        ]
        .into()
    }

    fn properties() -> &'static [PropertyMetadata] {
        static REDIS: OnceLock<Vec<PropertyMetadata>> = OnceLock::new();
        REDIS.get_or_init(|| {
            oxbloom_redis::PROPERTIES
                .iter()
                .map(|&(key, ty, default, text)| PropertyMetadata::new(key, ty, default, text))
                .collect()
        })
    }
}

/// The settings of the `redis` keys; the `ConfigError` stays the typed source.
fn redis_settings(config: Arc<Config>) -> Result<RedisSettings, DiError> {
    RedisSettings::from_config(&config).map_err(DiError::creation_from::<RedisSettings>)
}

/// The client. The bundle is resolved first, so an unknown bundle name is a configuration error
/// on its key that lists the available names.
fn redis_client(
    settings: Arc<RedisSettings>,
    #[cfg(feature = "ssl")] bundles: Option<Arc<SslBundles>>,
) -> Result<RedisClient, DiError> {
    let tls = settings
        .ssl_bundle
        .as_deref()
        .map(|name| {
            #[cfg(feature = "ssl")]
            return bundle_material(name, bundles.as_deref());
            #[cfg(not(feature = "ssl"))]
            return bundle_material(name);
        })
        .transpose()
        .map_err(DiError::creation_from::<RedisClient>)?;
    RedisClient::build(&settings, tls)
        .map_err(|error| DiError::creation_from::<RedisClient>(RedisBuildError(error)))
}

/// The PEM material of the bundle `name`, or an error on `redis.ssl-bundle` that lists the
/// available bundle names (never a path or file content).
#[cfg(feature = "ssl")]
fn bundle_material(name: &str, bundles: Option<&SslBundles>) -> Result<TlsMaterial, ConfigError> {
    let bundle = bundles.and_then(|b| b.get(name).ok()).ok_or_else(|| {
        let available = crate::web::available(bundles);
        ConfigError::invalid(
            SSL_BUNDLE,
            format!("names an SSL bundle that does not exist; available bundles: {available}"),
        )
    })?;
    Ok(TlsMaterial::from_bundle(&bundle))
}

/// Without the feature `ssl` there are no bundles: a named one is an error.
#[cfg(not(feature = "ssl"))]
fn bundle_material(_name: &str) -> Result<TlsMaterial, ConfigError> {
    Err(ConfigError::invalid(
        SSL_BUNDLE,
        "needs the `ssl` feature of `oxbloom-boot`; available bundles: none",
    ))
}

fn redis_service(connection: Arc<RedisConnection>, settings: Arc<RedisSettings>) -> RedisService {
    RedisService {
        connection,
        check: settings
            .connect_on_startup
            .then_some(settings.connect_timeout),
    }
}

#[cfg(feature = "session-redis")]
fn session_store(
    connection: Arc<RedisConnection>,
    settings: Arc<RedisSettings>,
) -> oxbloom_redis::RedisSessionStore {
    oxbloom_redis::RedisSessionStore::new(
        (*connection).clone(),
        &settings.session_key_prefix,
        settings.command_timeout,
    )
}

/// The client could not be built. The `Display` is the fixed text of the [`RedisError`], which
/// stays the source.
#[derive(Debug)]
pub(crate) struct RedisBuildError(pub(crate) RedisError);

impl fmt::Display for RedisBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for RedisBuildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// The check at start failed. The `Display` is the fixed text of the [`RedisError`], which stays
/// the source.
#[derive(Debug)]
pub(crate) struct RedisUnreachable(pub(crate) RedisError);

impl fmt::Display for RedisUnreachable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for RedisUnreachable {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// Checks the connection bean at start. There is nothing to stop: the connection closes when its
/// last clone is dropped.
struct RedisService {
    connection: Arc<RedisConnection>,
    /// The limit of the check, or `None` without `redis.connect-on-startup`.
    check: Option<Duration>,
}

#[async_trait]
impl Service for RedisService {
    async fn start(&self) -> Result<(), ServiceError> {
        if let Some(limit) = self.check {
            self.connection
                .ping(limit)
                .await
                .map_err(|error| ServiceError::new(RedisUnreachable(error)))?;
        }
        Ok(())
    }

    async fn stop(&self) {}

    /// `false`: an application whose runners do the work ends after them.
    fn keeps_running(&self) -> bool {
        false
    }

    /// `i32::MIN`: the check comes before the services of higher phases start.
    fn phase(&self) -> i32 {
        i32::MIN
    }

    fn name(&self) -> &'static str {
        "Redis"
    }
}
