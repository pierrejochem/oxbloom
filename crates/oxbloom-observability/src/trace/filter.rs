//! The tracing filter for `oxbloom-web` applications.

use std::fmt;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use oxbloom_web::{Filter, MatchSlot, Next, Request, Response, order};
use tracing::Instrument;
use tracing::field::{Empty, display};

use super::context::TraceContext;
use super::sink::{FinishedSpan, SpanSink, end_nanos, unix_nanos};
use crate::http::{UNMATCHED, method_tag};

/// A [`Filter`] that gives every request a W3C trace context and runs it inside the span
/// `http.request`.
///
/// When the filter trusts incoming headers (the default) and the request has exactly one valid
/// `traceparent`, the trace is continued: the request gets the caller's trace id and flags, a
/// new span id, and the caller's id as its parent. A `tracestate` is kept only next to a valid
/// `traceparent`, when there is exactly one value of at most 512 printable ASCII bytes. In any
/// other case, and always when the filter does not trust incoming headers, a new sampled trace
/// is started. A value over 512 bytes is refused without being parsed.
///
/// The span has the level ERROR and the target `oxbloom::trace`, so it is enabled under every
/// level directive except `off`, as a root level or as the level of the target
/// `oxbloom::trace`. Its fields are
/// `trace_id`, `span_id`, `parent_span_id` (only when there is a parent), `method` (one of the
/// nine standard methods, or `OTHER`), and, after the rest of the chain has answered, `uri`
/// (the pattern of the matched route, or `UNMATCHED`) and `status`. Only validated ids reach a
/// field. The raw path, the query string, header values and the `tracestate` never become a
/// field, and the filter adds no header to the response.
///
/// The rest of the chain runs with the context as [`TraceContext::current`]. A task started
/// with `tokio::spawn` does not inherit it; use [`TraceContext::scope`] to carry it over. When
/// the request future is dropped, for example because the client went away, the span closes
/// without `uri` and `status`, and no context is left behind.
///
/// With [`TracingFilter::with_sink`] the filter also hands one [`FinishedSpan`] of every
/// sampled request to a [`SpanSink`]. Without a sink it does no more than before.
///
/// The filter takes the slot [`order::TRACING`] (-450): inside the request timer, so that the
/// request log, error handling, the security chain and the handler run inside the span.
///
/// # Examples
///
/// ```
/// use oxbloom_observability::{TraceContext, TracingFilter};
/// use oxbloom_web::{App, HttpMethod, Request, Route};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let app = App::new()
///     .filter(TracingFilter::new())
///     .route(Route::new(HttpMethod::Get, "/trace", |_| async {
///         TraceContext::current().map(|c| c.trace_id.to_string()).unwrap_or_default()
///     }))?;
/// let mut req = Request::new(HttpMethod::Get, "/trace");
/// req.headers.insert(
///     "traceparent",
///     "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".parse()?,
/// );
/// let res = app.handle(req).await;
/// assert_eq!(res.body(), "4bf92f3577b34da6a3ce929d0e0e4736");
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct TracingFilter {
    trust_incoming: bool,
    sink: Option<Arc<dyn SpanSink>>,
}

impl fmt::Debug for TracingFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TracingFilter")
            .field("trust_incoming", &self.trust_incoming)
            .field("sink", &self.sink.is_some())
            .finish()
    }
}

impl TracingFilter {
    /// Creates a filter that continues a valid incoming `traceparent`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::TracingFilter;
    /// use oxbloom_web::{Filter, order};
    ///
    /// assert_eq!(TracingFilter::new().order(), order::TRACING);
    /// ```
    #[must_use]
    pub fn new() -> TracingFilter {
        TracingFilter::with_trust_incoming(true)
    }

    /// Creates a filter that continues a valid incoming `traceparent` when `trust` is `true`,
    /// and otherwise ignores the `traceparent` and `tracestate` headers and starts a new trace
    /// for every request, as an edge service that faces the internet should.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::{TraceContext, TracingFilter};
    /// use oxbloom_web::{App, HttpMethod, Request, Route};
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let app = App::new()
    ///     .filter(TracingFilter::with_trust_incoming(false))
    ///     .route(Route::new(HttpMethod::Get, "/trace", |_| async {
    ///         TraceContext::current().map(|c| c.trace_id.to_string()).unwrap_or_default()
    ///     }))?;
    /// let mut req = Request::new(HttpMethod::Get, "/trace");
    /// req.headers.insert(
    ///     "traceparent",
    ///     "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".parse()?,
    /// );
    /// let res = app.handle(req).await;
    /// assert_ne!(res.body(), "4bf92f3577b34da6a3ce929d0e0e4736");
    /// assert_eq!(res.body().len(), 32);
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn with_trust_incoming(trust: bool) -> TracingFilter {
        TracingFilter {
            trust_incoming: trust,
            sink: None,
        }
    }

    /// Sets the sink that gets one [`FinishedSpan`] for every sampled request.
    ///
    /// The span is handed over when the request ends, with the status of the answer, or when the
    /// request future is dropped, with `dropped` set and no status. A request whose flag
    /// `sampled` is not set hands over nothing. The route is the pattern of the matched route,
    /// and the method is one of the nine standard names or `_OTHER`; the raw path, the query
    /// string and header values never reach the sink. The filter does not wait for the sink.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::{Arc, Mutex};
    /// use oxbloom_observability::{FinishedSpan, SpanSink, TracingFilter};
    /// use oxbloom_web::{App, HttpMethod, Request, Route};
    ///
    /// #[derive(Default)]
    /// struct Collect(Mutex<Vec<FinishedSpan>>);
    ///
    /// impl SpanSink for Collect {
    ///     fn finish(&self, span: FinishedSpan) {
    ///         self.0.lock().unwrap().push(span);
    ///     }
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let collect = Arc::new(Collect::default());
    /// let sink: Arc<dyn SpanSink> = collect.clone();
    /// let app = App::new()
    ///     .filter(TracingFilter::new().with_sink(sink))
    ///     .route(Route::new(HttpMethod::Get, "/users/{id}", |_| async { "ok" }))?;
    /// app.handle(Request::new(HttpMethod::Get, "/users/7")).await;
    /// let spans = collect.0.lock().unwrap();
    /// assert_eq!(spans.len(), 1);
    /// assert_eq!(spans[0].route.as_deref(), Some("/users/{id}"));
    /// assert_eq!(spans[0].status, Some(200));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn with_sink(mut self, sink: Arc<dyn SpanSink>) -> TracingFilter {
        self.sink = Some(sink);
        self
    }

    /// The context of a request: the child of a valid incoming context, or a new trace.
    fn context(&self, req: &Request) -> TraceContext {
        let incoming = if self.trust_incoming {
            TraceContext::incoming(
                req.headers
                    .get_all("traceparent")
                    .iter()
                    .map(|value| value.as_bytes()),
                req.headers
                    .get_all("tracestate")
                    .iter()
                    .map(|value| value.as_bytes()),
            )
        } else {
            None
        };
        match incoming {
            Some(caller) => caller.child(),
            None => TraceContext::new_root(),
        }
    }
}

impl Default for TracingFilter {
    /// The same as [`TracingFilter::new`]: incoming headers are trusted.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::TracingFilter;
    /// use oxbloom_web::{Filter, order};
    ///
    /// assert_eq!(TracingFilter::default().order(), order::TRACING);
    /// ```
    fn default() -> Self {
        TracingFilter::new()
    }
}

#[async_trait::async_trait]
impl Filter for TracingFilter {
    async fn filter(&self, mut req: Request, next: Next<'_>) -> Response {
        let slot = MatchSlot::attach(&mut req);
        let ctx = self.context(&req);
        let span = tracing::error_span!(
            target: "oxbloom::trace",
            "http.request",
            trace_id = %ctx.trace_id,
            span_id = %ctx.span_id,
            parent_span_id = Empty,
            method = method_tag(&req.method),
            uri = Empty,
            status = Empty,
        );
        if let Some(parent) = ctx.parent_span_id {
            span.record("parent_span_id", display(parent));
        }
        // Only a sampled request with a sink pays for the clock and the guard.
        let mut guard = match self.sink.as_deref() {
            Some(sink) if ctx.sampled => Some(SpanGuard {
                sink,
                ctx: ctx.clone(),
                slot: slot.clone(),
                method: method_tag(&req.method),
                start_unix: unix_nanos(SystemTime::now()),
                start: Instant::now(),
                done: false,
            }),
            _ => None,
        };
        // The span is entered on every poll and left between polls; the task-local covers
        // exactly the rest of the chain and is gone when it returns or is dropped.
        let res = ctx.scope(next.run(req)).instrument(span.clone()).await;
        let pattern = slot.get();
        span.record("uri", pattern.as_deref().unwrap_or(UNMATCHED));
        span.record("status", res.status().as_u16());
        if let Some(guard) = guard.as_mut() {
            guard.finish(pattern, res.status().as_u16());
        }
        res
    }

    fn order(&self) -> i32 {
        order::TRACING
    }
}

/// Hands the span of a sampled request to the sink exactly once: when the chain has answered, or
/// when the request future is dropped before that. It lives on the stack of the filter and is
/// never held across a lock or an await of the sink.
struct SpanGuard<'a> {
    sink: &'a dyn SpanSink,
    ctx: TraceContext,
    slot: MatchSlot,
    method: &'static str,
    start_unix: u64,
    start: Instant,
    done: bool,
}

impl SpanGuard<'_> {
    /// Hands over the span of an answered request. The route is moved, not copied.
    fn finish(&mut self, route: Option<String>, status: u16) {
        self.done = true;
        let end = end_nanos(self.start_unix, self.start.elapsed());
        self.sink.finish(FinishedSpan::from_parts(
            &self.ctx,
            self.start_unix,
            end,
            route,
            Some(status),
            self.method,
        ));
    }
}

impl Drop for SpanGuard<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let end = end_nanos(self.start_unix, self.start.elapsed());
        let mut span = FinishedSpan::from_parts(
            &self.ctx,
            self.start_unix,
            end,
            self.slot.get(),
            None,
            self.method,
        );
        span.dropped = true;
        self.sink.finish(span);
    }
}
