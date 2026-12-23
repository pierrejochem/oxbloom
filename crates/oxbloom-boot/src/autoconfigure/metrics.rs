//! `MetricsAutoConfiguration`: the `oxbloom-observability` registry of the
//! `management.metrics` section, the `process.uptime` gauge and the request timer filter.

use std::sync::Arc;
use std::time::Instant;

use oxbloom_config::Config;
use oxbloom_di::{Conditions, Configuration, ContainerBuilder, DiError, component};
use oxbloom_observability::{MeterRegistry, MetricsFilter, MetricsSettings, Tags};
use oxbloom_web::Filter;

use crate::autoconfig::{AutoConfiguration, ConfigRef};
use crate::metadata::PropertyMetadata;

/// The name of the gauge of the seconds since the start.
const UPTIME: &str = "process.uptime";

/// Registers the metrics registry, the `process.uptime` gauge and, by default, the filter that
/// times every HTTP request, unless `management.endpoints.enabled` or
/// `management.metrics.enabled` is set to anything other than `true`.
///
/// Available with the cargo feature `metrics`. The group runs when both keys are missing or
/// `true` (the condition `on_property_value_or_missing`); the conditions report names the key
/// of a skip. It registers:
///
/// - the [`MetricsSettings`] of the `management.metrics` keys; an unknown key or a bad value
///   fails the build with `DiError::Creation` whose source is the `ConfigError` naming the key;
/// - a [`MeterRegistry`] with the limits and buckets of the settings, unless the application
///   registered one (`on_missing_bean`);
/// - the gauge `process.uptime` on that registry: the seconds since the container created the
///   gauge's bean, which is while the application starts, with the base unit `seconds`;
/// - when `management.metrics.http-server.enabled` is missing or `true`, a [`MetricsFilter`]
///   as `dyn Filter`, unless the application registered one. Like the request log filter it
///   has no condition on a `dyn Controller`, and it declares the outermost slot
///   `order::METRICS`, so it also times the answers of the security chain.
///
/// It runs before `ActuatorAutoConfiguration`, which adds the registry to the actuator
/// controller (the endpoints `/metrics`, `/metrics/{name}` and `/prometheus`), and before
/// `WebServerAutoConfiguration`, which collects the filter.
///
/// # Examples
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use oxbloom_boot::{AutoConfiguration, Banner, MetricsAutoConfiguration, OxbloomApplication, RunListener};
/// use oxbloom_config::Config;
/// use oxbloom_di::Container;
/// use oxbloom_observability::{MeterRegistry, MetricsFilter};
///
/// #[derive(Clone, Default)]
/// struct Seen(Arc<Mutex<Option<(Arc<MeterRegistry>, bool)>>>);
/// impl RunListener for Seen {
///     fn context_ready(&self, c: &Container) {
///         let filter = c.get::<MetricsFilter>().is_ok();
///         *self.0.lock().unwrap() = Some((c.get::<MeterRegistry>().unwrap(), filter));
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
///         .auto_configuration::<MetricsAutoConfiguration>()
///         .run()
/// };
///
/// let seen = Seen::default();
/// run("", seen.clone()).await?;
/// let (registry, filter) = seen.0.lock().unwrap().take().unwrap();
/// assert!(filter);
/// assert!(registry.describe("process.uptime", &[]).is_some());
///
/// // Without the request timer the registry stays.
/// let seen = Seen::default();
/// run("[management.metrics.http-server]\nenabled = false", seen.clone()).await?;
/// assert!(!seen.0.lock().unwrap().take().unwrap().1);
///
/// // A limit of 0 fails the build; the error names the key.
/// let err = run("[management.metrics]\nmax-meters = 0", Seen::default()).await.unwrap_err();
/// let cause = err.find_cause::<oxbloom_config::ConfigError>().unwrap();
/// assert!(cause.to_string().contains("management.metrics.max-meters"));
///
/// let keys: Vec<_> = MetricsAutoConfiguration::properties().iter().map(|p| p.key).collect();
/// assert_eq!(keys.len(), 5);
/// assert_eq!(keys[0], "management.metrics.enabled");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[component]
pub struct MetricsAutoConfiguration;

impl Configuration for MetricsAutoConfiguration {
    fn register(builder: ContainerBuilder) -> ContainerBuilder {
        builder
            .try_bean(metrics_settings)
            .bean(meter_registry)
            .on_missing_bean::<MeterRegistry>()
            .bean(process_uptime)
            .bean(|registry: Arc<MeterRegistry>| MetricsFilter::new(registry))
            .order(i32::MIN)
            .provides(|f: Arc<MetricsFilter>| -> Arc<dyn Filter> { f })
            .on_missing_bean::<MetricsFilter>()
            .on_property_value_or_missing("management.metrics.http-server.enabled", "true")
    }
}

impl AutoConfiguration for MetricsAutoConfiguration {
    /// Backs off when the actuator or metrics are switched off.
    fn conditions() -> Conditions {
        Conditions::new()
            .on_property_value_or_missing("management.endpoints.enabled", "true")
            .on_property_value_or_missing("management.metrics.enabled", "true")
    }

    /// The actuator reads the registry bean and the server collects the filters when they are
    /// built, so this runs first.
    fn before() -> Vec<ConfigRef> {
        vec![
            ConfigRef::of::<super::ActuatorAutoConfiguration>(),
            ConfigRef::of::<super::WebServerAutoConfiguration>(),
        ]
    }

    fn properties() -> &'static [PropertyMetadata] {
        &METRICS
    }
}

/// The settings of the `management.metrics` keys; the `ConfigError` stays the typed source.
fn metrics_settings(config: Arc<Config>) -> Result<MetricsSettings, DiError> {
    MetricsSettings::from_config(&config).map_err(DiError::creation_from::<MetricsSettings>)
}

/// The registry with the limits and buckets of the settings.
fn meter_registry(settings: Arc<MetricsSettings>) -> MeterRegistry {
    MeterRegistry::new((*settings).clone())
}

/// The bean that registered the `process.uptime` gauge; it holds nothing.
struct ProcessUptime;

/// Registers the gauge of the seconds since this bean was created. A name already taken by a
/// meter of another kind in an application registry keeps that meter and logs a warning.
fn process_uptime(registry: Arc<MeterRegistry>) -> ProcessUptime {
    let start = Instant::now();
    let _ = registry.describe_meter(UPTIME, "The uptime of the application.", Some("seconds"));
    if registry
        .gauge_fn(UPTIME, Tags::none(), move || start.elapsed().as_secs_f64())
        .is_err()
    {
        tracing::warn!(
            target: "oxbloom::boot",
            "the process.uptime gauge is not exported, because its name is taken by another meter"
        );
    }
    ProcessUptime
}

// `METRICS` converts exactly five entries, so a new key must be added there too.
const _: () = assert!(MetricsSettings::PROPERTIES.len() == 5);

/// The five keys of `MetricsSettings::PROPERTIES`, in its order (pinned by a test).
static METRICS: [PropertyMetadata; 5] = {
    let p = MetricsSettings::PROPERTIES;
    [
        PropertyMetadata::new(p[0].0, p[0].1, Some(p[0].2), p[0].3),
        PropertyMetadata::new(p[1].0, p[1].1, Some(p[1].2), p[1].3),
        PropertyMetadata::new(p[2].0, p[2].1, Some(p[2].2), p[2].3),
        PropertyMetadata::new(p[3].0, p[3].1, Some(p[3].2), p[3].3),
        PropertyMetadata::new(p[4].0, p[4].1, Some(p[4].2), p[4].3),
    ]
};
