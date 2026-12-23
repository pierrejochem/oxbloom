//! The OTLP span export of `TracingAutoConfiguration` (feature `otlp`): the `OtlpExporter`
//! bean, the check that the shared HTTP client follows no redirects, and the service that
//! starts and stops the exporter's worker with the run.

use std::sync::Arc;

use async_trait::async_trait;
use oxbloom_config::{Config, ConfigError};
use oxbloom_di::DiError;
use oxbloom_http_client::{HttpClient, HttpClientSettings};
#[cfg(feature = "metrics")]
use oxbloom_observability::MeterRegistry;
use oxbloom_observability::{OtlpExporter, TracingSettings};

use crate::error::ServiceError;
use crate::service::Service;

/// The key of the bean condition, and the key every failure of the exporter bean names.
pub(super) const ENABLED: &str = "management.tracing.otlp.enabled";

/// The exporter of the `management.tracing.otlp` settings over the `dyn HttpClient` bean, with
/// the drop counters on the `MeterRegistry` bean when there is one (feature `metrics`).
///
/// Every failure is a `DiError::Creation` for `OtlpExporter` whose source is a
/// `ConfigError::Invalid`: on `management.tracing.otlp.enabled` without a client, or while
/// `http.client.follow-redirects` is above 0 (a followed redirect to another origin keeps the
/// export headers, which may hold a credential), and otherwise the exporter's own error that
/// names the key. No error shows a configured value.
pub(super) fn otlp_exporter(
    config: Arc<Config>,
    settings: Arc<TracingSettings>,
    client: Option<Arc<dyn HttpClient>>,
    #[cfg(feature = "metrics")] registry: Option<Arc<MeterRegistry>>,
) -> Result<OtlpExporter, DiError> {
    let creation = DiError::creation_from::<OtlpExporter>;
    let Some(client) = client else {
        return Err(creation(ConfigError::invalid(
            ENABLED,
            "needs a `dyn HttpClient` bean, from `HttpClientAutoConfiguration` or the \
             application, to send the spans",
        )));
    };
    // The key is read even when the application registered its own client, whose redirect
    // policy is then its own responsibility.
    let client_settings = HttpClientSettings::from_config(&config).map_err(creation)?;
    if client_settings.follow_redirects > 0 {
        return Err(creation(ConfigError::invalid(
            ENABLED,
            "cannot be true while `http.client.follow-redirects` is above 0, because a \
             followed redirect keeps the export headers; set `http.client.follow-redirects` \
             to 0",
        )));
    }
    #[cfg(feature = "metrics")]
    let registry = registry.as_deref();
    #[cfg(not(feature = "metrics"))]
    let registry = None;
    OtlpExporter::new(&settings.otlp, client, registry).map_err(creation)
}

/// Starts the worker of the [`OtlpExporter`] bean with the run and sends the last spans when
/// the run stops.
///
/// Registered as a `dyn Service` by `TracingAutoConfiguration` with the cargo feature `otlp`
/// when `management.tracing.otlp.enabled` is `true`. Its phase is 0, so it starts before the
/// web server (phase `i32::MAX`) and stops after it, when no more requests finish. It keeps no
/// run alive: an application without a server ends after its runners, and the spans they
/// finished are still sent at the stop.
///
/// `stop` sends what is left within the exporter's `timeout`; boot's shared stop deadline
/// (`shutdown_timeout`, default 30 seconds) can cut it shorter, and the spans still unsent
/// then are dropped.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_boot::{OtlpExporterService, Service};
/// use oxbloom_http_client::{HttpClient, HttpClientError, Request, Response};
/// use oxbloom_observability::{FinishedSpan, OtlpExporter, OtlpSettings, SpanSink, TraceContext};
///
/// struct Collector;
///
/// #[async_trait::async_trait]
/// impl HttpClient for Collector {
///     async fn execute(&self, _: Request) -> Result<Response, HttpClientError> {
///         Ok(Response::new(http::StatusCode::OK, http::HeaderMap::new(), Vec::new()))
///     }
/// }
///
/// let mut settings = OtlpSettings::default();
/// settings.endpoint = Some("http://localhost:4318".to_owned());
/// let exporter = Arc::new(OtlpExporter::new(&settings, Arc::new(Collector), None)?);
/// let service = OtlpExporterService::new(exporter.clone());
/// assert_eq!(service.phase(), 0);
/// assert!(!service.keeps_running());
///
/// # tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
/// service.start().await?;
/// exporter.finish(FinishedSpan::new(&TraceContext::new_root(), 1, 2, None, Some(200), "GET"));
/// service.stop().await;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// The beans that `TracingAutoConfiguration` registers over an application's `dyn HttpClient`
/// bean:
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use oxbloom_boot::{Banner, OtlpExporterService, OxbloomApplication, RunListener, TracingAutoConfiguration};
/// use oxbloom_config::Config;
/// use oxbloom_di::Container;
/// use oxbloom_http_client::{HttpClient, HttpClientError, Request, Response};
/// use oxbloom_observability::{OtlpExporter, TracingFilter};
///
/// struct Collector;
///
/// #[async_trait::async_trait]
/// impl HttpClient for Collector {
///     async fn execute(&self, _: Request) -> Result<Response, HttpClientError> {
///         Ok(Response::new(http::StatusCode::OK, http::HeaderMap::new(), Vec::new()))
///     }
/// }
///
/// #[derive(Clone, Default)]
/// struct Seen(Arc<Mutex<Option<(bool, bool, String)>>>);
/// impl RunListener for Seen {
///     fn context_ready(&self, c: &Container) {
///         let filter = format!("{:?}", c.get::<TracingFilter>().unwrap());
///         let beans = (c.get::<OtlpExporter>().is_ok(), c.get::<OtlpExporterService>().is_ok());
///         *self.0.lock().unwrap() = Some((beans.0, beans.1, filter));
///     }
/// }
///
/// # tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
/// let seen = Seen::default();
/// OxbloomApplication::builder()
///     .with_config(Config::from_str(
///         "[management.tracing.otlp]\nenabled = true\nendpoint = \"http://localhost:4318\"",
///     )?)
///     .banner(Banner::off())
///     .output(std::io::sink())
///     .listener(seen.clone())
///     .auto_configuration::<TracingAutoConfiguration>()
///     .configure(|b| {
///         b.instance(Collector).provides(|c: Arc<Collector>| -> Arc<dyn HttpClient> { c })
///     })
///     .run()
///     .await?;
/// let (exporter, service, filter) = seen.0.lock().unwrap().take().unwrap();
/// assert!(exporter && service);
/// assert!(filter.contains("sink: true"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug)]
pub struct OtlpExporterService {
    exporter: Arc<OtlpExporter>,
}

impl OtlpExporterService {
    /// A service for `exporter`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    /// use oxbloom_boot::{OtlpExporterService, Service};
    /// use oxbloom_http_client::{HttpClient, HttpClientError, Request, Response};
    /// use oxbloom_observability::{OtlpExporter, OtlpSettings};
    ///
    /// struct Unused;
    ///
    /// #[async_trait::async_trait]
    /// impl HttpClient for Unused {
    ///     async fn execute(&self, _: Request) -> Result<Response, HttpClientError> {
    ///         Err(HttpClientError::Network)
    ///     }
    /// }
    ///
    /// let mut settings = OtlpSettings::default();
    /// settings.endpoint = Some("https://collector.example.test".to_owned());
    /// let exporter = OtlpExporter::new(&settings, Arc::new(Unused), None)?;
    /// let service = OtlpExporterService::new(Arc::new(exporter));
    /// assert_eq!(service.name(), "OtlpExporter");
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn new(exporter: Arc<OtlpExporter>) -> OtlpExporterService {
        OtlpExporterService { exporter }
    }
}

#[async_trait]
impl Service for OtlpExporterService {
    /// Starts the exporter's worker; never fails. Spans finished before wait in the queue.
    async fn start(&self) -> Result<(), ServiceError> {
        self.exporter.start();
        Ok(())
    }

    /// Closes the queue and sends what is left (see [`OtlpExporter::shutdown`]).
    async fn stop(&self) {
        self.exporter.shutdown().await;
    }

    /// 0: before the web server at start, after it at stop.
    fn phase(&self) -> i32 {
        0
    }

    fn name(&self) -> &'static str {
        "OtlpExporter"
    }

    /// `false`: the exporter only sends what the rest of the application produces.
    fn keeps_running(&self) -> bool {
        false
    }
}
