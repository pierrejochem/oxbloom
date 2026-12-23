//! `TracingAutoConfiguration`: the `management.tracing` settings and the filter that gives every
//! HTTP request a W3C trace context.

use std::sync::Arc;

use oxbloom_config::Config;
use oxbloom_di::{Conditions, Configuration, ContainerBuilder, DiError, component};
use oxbloom_observability::{TracingFilter, TracingSettings};
use oxbloom_web::Filter;

use crate::autoconfig::{AutoConfiguration, ConfigRef};
use crate::metadata::PropertyMetadata;

/// Registers the [`TracingFilter`], which gives every HTTP request a W3C trace context, unless
/// `management.tracing.enabled` is set to anything other than `true`.
///
/// Available with the cargo feature `tracing`. The group runs when the key is missing or `true`
/// (the condition `on_property_value_or_missing`); the conditions report names the key of a
/// skip. It registers:
///
/// - the [`TracingSettings`] of the `management.tracing` keys; an unknown key or a bad value
///   fails the build with `DiError::Creation` whose source is the `ConfigError` naming the key;
/// - a [`TracingFilter`] as `dyn Filter`, which continues a valid incoming `traceparent` unless
///   `management.tracing.trust-incoming` is `false`, unless the application registered a
///   `TracingFilter` of its own (`on_missing_bean`). It declares the slot `order::TRACING`
///   (-450): inside the metrics timer, and outside the request log, error handling and the
///   security chain, so the span covers them and `TraceContext::current()` works in a handler
///   behind authentication.
///
/// It runs before `ActuatorAutoConfiguration` and before `WebServerAutoConfiguration`, which
/// collects the filter. With the feature `actuator`, `management.tracing` is accepted by the
/// actuator settings, which would otherwise reject the unknown section.
///
/// # Examples
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use oxbloom_boot::{AutoConfiguration, Banner, OxbloomApplication, RunListener, TracingAutoConfiguration};
/// use oxbloom_config::Config;
/// use oxbloom_di::Container;
/// use oxbloom_observability::{TracingFilter, TracingSettings};
///
/// #[derive(Clone, Default)]
/// struct Seen(Arc<Mutex<Option<(bool, bool)>>>);
/// impl RunListener for Seen {
///     fn context_ready(&self, c: &Container) {
///         let trust = c.get::<TracingSettings>().unwrap().trust_incoming;
///         *self.0.lock().unwrap() = Some((c.get::<TracingFilter>().is_ok(), trust));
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
///         .auto_configuration::<TracingAutoConfiguration>()
///         .run()
/// };
///
/// let seen = Seen::default();
/// run("", seen.clone()).await?;
/// assert_eq!(seen.0.lock().unwrap().take(), Some((true, true)));
///
/// let seen = Seen::default();
/// run("[management.tracing]\ntrust-incoming = false", seen.clone()).await?;
/// assert_eq!(seen.0.lock().unwrap().take(), Some((true, false)));
///
/// // A value that is not a boolean fails the build; the error names the key.
/// let err = run("[management.tracing]\ntrust-incoming = \"maybe\"", Seen::default())
///     .await
///     .unwrap_err();
/// let cause = err.find_cause::<oxbloom_config::ConfigError>().unwrap();
/// assert!(cause.to_string().contains("management.tracing.trust-incoming"));
///
/// let keys: Vec<_> = TracingAutoConfiguration::properties().iter().map(|p| p.key).collect();
/// assert_eq!(keys, ["management.tracing.enabled", "management.tracing.trust-incoming"]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[component]
pub struct TracingAutoConfiguration;

impl Configuration for TracingAutoConfiguration {
    fn register(builder: ContainerBuilder) -> ContainerBuilder {
        builder
            .try_bean(tracing_settings)
            .bean(|settings: Arc<TracingSettings>| {
                TracingFilter::with_trust_incoming(settings.trust_incoming)
            })
            .order(i32::MIN)
            .provides(|f: Arc<TracingFilter>| -> Arc<dyn Filter> { f })
            .on_missing_bean::<TracingFilter>()
    }
}

impl AutoConfiguration for TracingAutoConfiguration {
    /// Backs off when tracing is switched off.
    fn conditions() -> Conditions {
        Conditions::new().on_property_value_or_missing("management.tracing.enabled", "true")
    }

    /// The actuator accepts the keys and the server collects the filters when they are built, so
    /// this runs first.
    fn before() -> Vec<ConfigRef> {
        #[cfg_attr(not(feature = "actuator"), allow(unused_mut))]
        let mut before = vec![ConfigRef::of::<super::WebServerAutoConfiguration>()];
        #[cfg(feature = "actuator")]
        before.push(ConfigRef::of::<super::ActuatorAutoConfiguration>());
        before
    }

    fn properties() -> &'static [PropertyMetadata] {
        &TRACING
    }
}

/// The settings of the `management.tracing` keys; the `ConfigError` stays the typed source.
fn tracing_settings(config: Arc<Config>) -> Result<TracingSettings, DiError> {
    TracingSettings::from_config(&config).map_err(DiError::creation_from::<TracingSettings>)
}

// `TRACING` converts exactly two entries, so a new key must be added there too.
const _: () = assert!(TracingSettings::PROPERTIES.len() == 2);

/// The two keys of `TracingSettings::PROPERTIES`, in its order (pinned by a test).
static TRACING: [PropertyMetadata; 2] = {
    let p = TracingSettings::PROPERTIES;
    [
        PropertyMetadata::new(p[0].0, p[0].1, Some(p[0].2), p[0].3),
        PropertyMetadata::new(p[1].0, p[1].1, Some(p[1].2), p[1].3),
    ]
};
