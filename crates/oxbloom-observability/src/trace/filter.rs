//! The tracing filter for `oxbloom-web` applications.

use oxbloom_web::{Filter, MatchSlot, Next, Request, Response, order};
use tracing::Instrument;
use tracing::field::{Empty, display};

use super::context::TraceContext;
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
#[derive(Clone, Debug)]
pub struct TracingFilter {
    trust_incoming: bool,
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
        }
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
        // The span is entered on every poll and left between polls; the task-local covers
        // exactly the rest of the chain and is gone when it returns or is dropped.
        let res = ctx.scope(next.run(req)).instrument(span.clone()).await;
        let pattern = slot.get();
        span.record("uri", pattern.as_deref().unwrap_or(UNMATCHED));
        span.record("status", res.status().as_u16());
        res
    }

    fn order(&self) -> i32 {
        order::TRACING
    }
}
