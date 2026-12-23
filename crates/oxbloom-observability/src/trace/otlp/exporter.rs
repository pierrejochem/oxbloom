//! `OtlpExporter`: the span sink that sends finished spans to an OTLP collector.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use oxbloom_config::{ConfigError, Secret};
use oxbloom_http_client::HttpClient;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::endpoint::traces_url;
use super::worker::Worker;
use crate::trace::otlp_settings::validate;
use crate::{Counter, FinishedSpan, MeterRegistry, OtlpSettings, SpanSink, Tags};

const TARGET: &str = "oxbloom::trace::otlp";
const DROPPED: &str = "oxbloom.tracing.spans.dropped";

/// The drop counters, one per reason.
struct Counters {
    queue_full: Counter,
    export_failed: Counter,
    shutdown: Counter,
}

impl Counters {
    fn new(registry: &MeterRegistry) -> Result<Self, crate::MeterError> {
        let counter = |reason: &str| registry.counter(DROPPED, Tags::of([("reason", reason)]));
        Ok(Self {
            queue_full: counter("queue_full")?,
            export_failed: counter("export_failed")?,
            shutdown: counter("shutdown")?,
        })
    }
}

/// What the exporter and its worker share.
pub(crate) struct Shared {
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, Secret<String>)>,
    pub(crate) timeout: std::time::Duration,
    pub(crate) batch_size: usize,
    pub(crate) flush_interval: std::time::Duration,
    pub(crate) service_name: String,
    pub(crate) client: Arc<dyn HttpClient>,
    counters: Option<Counters>,
    /// Spans dropped on a full queue that the worker has not warned about yet.
    pub(crate) queue_full_pending: AtomicU64,
    /// Set by `shutdown`; a span offered to a closed queue then counts as `shutdown`.
    stopping: AtomicBool,
}

impl Shared {
    pub(crate) fn count_export_failed(&self, spans: usize) {
        if let Some(counters) = &self.counters {
            counters.export_failed.add(spans as u64);
        }
    }

    pub(crate) fn count_shutdown(&self, spans: usize) {
        if let Some(counters) = &self.counters {
            counters.shutdown.add(spans as u64);
        }
    }
}

/// The parts that `start` and `shutdown` take out.
#[derive(Default)]
struct State {
    receiver: Option<mpsc::Receiver<FinishedSpan>>,
    stop: Option<oneshot::Sender<Instant>>,
    worker: Option<JoinHandle<()>>,
    started: bool,
}

/// A [`SpanSink`] that sends finished spans to an OpenTelemetry collector as OTLP/HTTP with
/// JSON, posted to the configured endpoint followed by `/v1/traces`.
///
/// [`finish`](SpanSink::finish) puts the span into a bounded queue of `max-queue-size` spans
/// with one non-blocking `try_send`; it never waits, logs or locks. A worker started by
/// [`start`](OtlpExporter::start) sends a batch when `batch-size` spans are waiting or
/// `flush-interval` has passed since the first span of the batch, one export at a time. A 2xx
/// answer is success. A 429 or 5xx answer, a timeout and a network error are retried, with at
/// most 3 attempts and waits of 1 s and 2 s; every other answer (redirects included) and every
/// other error drops the batch. Each attempt runs in its own task under the `timeout`, so a
/// hanging or panicking client cannot stop the worker. [`shutdown`](OtlpExporter::shutdown)
/// sends what is left within one `timeout`.
///
/// Dropped spans are counted in the counter `oxbloom.tracing.spans.dropped` with the tag
/// `reason` (`queue_full`, `export_failed` or `shutdown`) when a registry is given, and a
/// warning at target `oxbloom::trace::otlp` names the cause and the count at most once per
/// minute. Neither the endpoint nor a header ever appears in a log line, an error or `Debug`.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_http_client::{HttpClient, HttpClientError, Request, Response};
/// use oxbloom_observability::{
///     FinishedSpan, MeterRegistry, OtlpExporter, OtlpSettings, SpanSink, TraceContext,
/// };
///
/// struct Collector;
///
/// #[async_trait::async_trait]
/// impl HttpClient for Collector {
///     async fn execute(&self, request: Request) -> Result<Response, HttpClientError> {
///         assert_eq!(request.url(), "http://localhost:4318/v1/traces");
///         Ok(Response::new(http::StatusCode::OK, http::HeaderMap::new(), Vec::new()))
///     }
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), oxbloom_config::ConfigError> {
/// let mut settings = OtlpSettings::default();
/// settings.endpoint = Some("http://localhost:4318".to_owned());
/// let registry = MeterRegistry::default();
/// let exporter = OtlpExporter::new(&settings, Arc::new(Collector), Some(&registry))?;
/// exporter.start();
/// exporter.finish(FinishedSpan::new(&TraceContext::new_root(), 1, 2, None, Some(200), "GET"));
/// exporter.shutdown().await;
/// # Ok(())
/// # }
/// ```
pub struct OtlpExporter {
    shared: Arc<Shared>,
    sender: mpsc::Sender<FinishedSpan>,
    state: Mutex<State>,
    plain_remote: bool,
    max_queue_size: usize,
}

impl OtlpExporter {
    /// Builds the exporter from `settings`, without starting its worker, so no Tokio runtime is
    /// needed yet. Spans finished before [`start`](OtlpExporter::start) wait in the queue.
    ///
    /// The settings get the checks of [`OtlpSettings::from_config`]; `enabled` is not read.
    /// With a `registry`, the three drop counters are created here, with the count 0. If the
    /// registry refuses them, the exporter logs one warning and runs without counting.
    ///
    /// # Errors
    ///
    /// Fails with [`ConfigError::Invalid`] that names the key and never shows a value when the
    /// endpoint is missing or not valid, or when a number, the service name or a header is
    /// outside its limits.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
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
    /// let client: Arc<dyn HttpClient> = Arc::new(Unused);
    /// let error = OtlpExporter::new(&OtlpSettings::default(), client.clone(), None).unwrap_err();
    /// assert!(error.to_string().contains("management.tracing.otlp.endpoint"));
    ///
    /// let mut settings = OtlpSettings::default();
    /// settings.endpoint = Some("https://collector.example.test".to_owned());
    /// assert!(OtlpExporter::new(&settings, client, None).is_ok());
    /// ```
    pub fn new(
        settings: &OtlpSettings,
        client: Arc<dyn HttpClient>,
        registry: Option<&MeterRegistry>,
    ) -> Result<OtlpExporter, ConfigError> {
        let headers = validate(settings)?;
        let endpoint = settings.endpoint.as_deref().unwrap_or_default();
        let url = traces_url(endpoint)?;
        let counters = registry.and_then(|registry| match Counters::new(registry) {
            Ok(counters) => Some(counters),
            Err(error) => {
                tracing::warn!(
                    target: TARGET,
                    error = %error,
                    "the OTLP drop counters could not be created; spans are exported without counting drops"
                );
                None
            }
        });
        let (sender, receiver) = mpsc::channel(settings.max_queue_size);
        let shared = Arc::new(Shared {
            url: url.url,
            headers,
            timeout: settings.timeout,
            batch_size: settings.batch_size,
            flush_interval: settings.flush_interval,
            service_name: settings.service_name.clone(),
            client,
            counters,
            queue_full_pending: AtomicU64::new(0),
            stopping: AtomicBool::new(false),
        });
        Ok(OtlpExporter {
            shared,
            sender,
            state: Mutex::new(State {
                receiver: Some(receiver),
                ..State::default()
            }),
            plain_remote: url.plain_remote,
            max_queue_size: settings.max_queue_size,
        })
    }

    /// Starts the worker that sends the queued spans. A second call, and a call after
    /// [`shutdown`](OtlpExporter::shutdown), does nothing.
    ///
    /// When the endpoint is plain `http` to a host other than `localhost` or a loopback
    /// address, the first call logs one warning that names the key
    /// `management.tracing.otlp.endpoint`, not the URL.
    ///
    /// # Panics
    ///
    /// Panics when called outside a Tokio runtime; the runtime needs the time driver.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    /// use oxbloom_http_client::{HttpClient, HttpClientError, Request, Response};
    /// use oxbloom_observability::{OtlpExporter, OtlpSettings};
    ///
    /// struct Ok200;
    ///
    /// #[async_trait::async_trait]
    /// impl HttpClient for Ok200 {
    ///     async fn execute(&self, _: Request) -> Result<Response, HttpClientError> {
    ///         Ok(Response::new(http::StatusCode::OK, http::HeaderMap::new(), Vec::new()))
    ///     }
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let mut settings = OtlpSettings::default();
    /// settings.endpoint = Some("http://127.0.0.1:4318".to_owned());
    /// let exporter = OtlpExporter::new(&settings, Arc::new(Ok200), None).unwrap();
    /// exporter.start();
    /// exporter.start();
    /// assert!(format!("{exporter:?}").contains("started: true"));
    /// exporter.shutdown().await;
    /// # }
    /// ```
    pub fn start(&self) {
        let mut state = self.lock();
        let Some(receiver) = state.receiver.take() else {
            return;
        };
        if self.plain_remote {
            tracing::warn!(
                target: TARGET,
                "management.tracing.otlp.endpoint uses plain http to a remote host, so spans and header values are sent unencrypted"
            );
        }
        let (stop, stopped) = oneshot::channel();
        let worker = Worker::new(self.shared.clone(), receiver, Some(stopped));
        state.worker = Some(tokio::spawn(worker.run()));
        state.stop = Some(stop);
        state.started = true;
    }

    /// Closes the queue and sends what is left, one attempt per batch, within one `timeout`
    /// from now. An attempt in flight is awaited until that deadline and a pending backoff is
    /// cut short. Spans still unsent at the deadline, and spans finished later, count as
    /// `shutdown`. Without [`start`](OtlpExporter::start), it drains the queue itself. A second
    /// call does nothing.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    /// use oxbloom_http_client::{HttpClient, HttpClientError, Request, Response};
    /// use oxbloom_observability::{
    ///     FinishedSpan, MeterRegistry, OtlpExporter, OtlpSettings, SpanSink, Tags, TraceContext,
    /// };
    ///
    /// struct Ok200;
    ///
    /// #[async_trait::async_trait]
    /// impl HttpClient for Ok200 {
    ///     async fn execute(&self, _: Request) -> Result<Response, HttpClientError> {
    ///         Ok(Response::new(http::StatusCode::OK, http::HeaderMap::new(), Vec::new()))
    ///     }
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let mut settings = OtlpSettings::default();
    /// settings.endpoint = Some("http://localhost:4318".to_owned());
    /// let registry = MeterRegistry::default();
    /// let exporter = OtlpExporter::new(&settings, Arc::new(Ok200), Some(&registry))?;
    /// exporter.shutdown().await;
    /// exporter.finish(FinishedSpan::new(&TraceContext::new_root(), 1, 2, None, None, "GET"));
    /// let late = registry.counter(
    ///     "oxbloom.tracing.spans.dropped",
    ///     Tags::of([("reason", "shutdown")]),
    /// )?;
    /// assert_eq!(late.count(), 1);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn shutdown(&self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        let (receiver, stop, worker) = {
            let mut state = self.lock();
            (
                state.receiver.take(),
                state.stop.take(),
                state.worker.take(),
            )
        };
        let deadline = Instant::now() + self.shared.timeout;
        if let Some(stop) = stop {
            // The worker drains the queue; it is gone if the send fails.
            let _ = stop.send(deadline);
        }
        if let Some(worker) = worker {
            let _ = worker.await;
        }
        if let Some(receiver) = receiver {
            let mut worker = Worker::new(self.shared.clone(), receiver, None);
            worker.set_deadline(deadline);
            worker.drain(Vec::new()).await;
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // `State` is changed only by `take` and plain stores, so a poisoned lock is usable.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl SpanSink for OtlpExporter {
    /// Puts `span` into the queue without waiting. On a full queue the span is dropped and
    /// counted as `queue_full`; after [`shutdown`](OtlpExporter::shutdown) it counts as
    /// `shutdown`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    /// use oxbloom_http_client::{HttpClient, HttpClientError, Request, Response};
    /// use oxbloom_observability::{
    ///     FinishedSpan, MeterRegistry, OtlpExporter, OtlpSettings, SpanSink, Tags, TraceContext,
    /// };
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
    /// settings.endpoint = Some("http://localhost:4318".to_owned());
    /// settings.max_queue_size = 1;
    /// settings.batch_size = 1;
    /// let registry = MeterRegistry::default();
    /// let exporter = OtlpExporter::new(&settings, Arc::new(Unused), Some(&registry)).unwrap();
    /// let ctx = TraceContext::new_root();
    /// exporter.finish(FinishedSpan::new(&ctx, 1, 2, None, Some(200), "GET"));
    /// exporter.finish(FinishedSpan::new(&ctx, 3, 4, None, Some(200), "GET"));
    /// let full = registry
    ///     .counter("oxbloom.tracing.spans.dropped", Tags::of([("reason", "queue_full")]))
    ///     .unwrap();
    /// assert_eq!(full.count(), 1);
    /// ```
    fn finish(&self, span: FinishedSpan) {
        match self.sender.try_send(span) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                if let Some(counters) = &self.shared.counters {
                    counters.queue_full.increment();
                }
                self.shared
                    .queue_full_pending
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Closed(_)) => {
                if self.shared.stopping.load(Ordering::SeqCst) {
                    self.shared.count_shutdown(1);
                } else {
                    self.shared.count_export_failed(1);
                }
            }
        }
    }
}

impl fmt::Debug for OtlpExporter {
    /// Shows the batch size, the queue size, the header count and whether the worker started;
    /// never the endpoint or a header.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    /// use oxbloom_config::Secret;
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
    /// settings.headers = vec![("x-api-key".to_owned(), Secret::new("k3y".to_owned()))];
    /// let exporter = OtlpExporter::new(&settings, Arc::new(Unused), None).unwrap();
    /// let text = format!("{exporter:?}");
    /// assert!(text.contains("headers: 1") && text.contains("started: false"));
    /// assert!(!text.contains("k3y") && !text.contains("collector"));
    /// ```
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OtlpExporter")
            .field("batch_size", &self.shared.batch_size)
            .field("max_queue_size", &self.max_queue_size)
            .field("headers", &format_args!("{}", self.shared.headers.len()))
            .field("started", &self.lock().started)
            .finish()
    }
}
