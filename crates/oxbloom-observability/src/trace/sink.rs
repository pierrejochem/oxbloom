//! The sink that receives the finished server span of a sampled request.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::context::TraceContext;
use super::id::{SpanId, TraceId};

/// The longest route attribute, in bytes.
const MAX_ROUTE: usize = 128;

/// The place where the finished server span of every sampled request goes.
///
/// `finish` runs on the request path, when the request ends or its future is dropped. An
/// implementation must never block, never wait for I/O and never panic; a sink that cannot take
/// the span drops it.
///
/// # Examples
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use oxbloom_observability::{FinishedSpan, SpanSink, TraceContext};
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
/// let collect = Arc::new(Collect::default());
/// let sink: Arc<dyn SpanSink> = collect.clone();
/// sink.finish(FinishedSpan::new(&TraceContext::new_root(), 1, 2, None, Some(200), "GET"));
/// assert_eq!(collect.0.lock().unwrap().len(), 1);
/// ```
pub trait SpanSink: Send + Sync {
    /// Takes one finished span. Never blocks and never panics.
    fn finish(&self, span: FinishedSpan);
}

/// One finished server span, as handed to a [`SpanSink`].
///
/// The times are nanoseconds since the Unix epoch. `method` is one of the nine standard method
/// names or `_OTHER`, so request text never reaches a sink through it. `dropped` is true when
/// the request future was dropped before an answer was made; such a span has no `status`.
///
/// `Debug` shows the length of the `tracestate`, never its text.
///
/// # Examples
///
/// ```
/// use oxbloom_observability::{FinishedSpan, TraceContext};
///
/// let ctx = TraceContext::new_root();
/// let span = FinishedSpan::new(&ctx, 100, 142, Some("/users/{id}"), Some(200), "GET");
/// assert_eq!(span.trace_id, ctx.trace_id);
/// assert_eq!(span.method, "GET");
/// assert!(!span.dropped);
/// assert_eq!(FinishedSpan::new(&ctx, 0, 0, None, None, "brew").method, "_OTHER");
/// ```
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FinishedSpan {
    /// The id of the whole trace.
    pub trace_id: TraceId,
    /// The id of this span.
    pub span_id: SpanId,
    /// The id of the span that started this one, when there is one.
    pub parent_span_id: Option<SpanId>,
    /// The start, in nanoseconds since the Unix epoch.
    pub start_unix_nanos: u64,
    /// The end, in nanoseconds since the Unix epoch.
    pub end_unix_nanos: u64,
    /// The OTLP method name: one of the nine standard methods, or `_OTHER`.
    pub method: &'static str,
    /// The matched route pattern, cut at 128 bytes, when the request had matched a route.
    pub route: Option<String>,
    /// The response status, when the request got an answer.
    pub status: Option<u16>,
    /// Whether the request future was dropped before it got an answer.
    pub dropped: bool,
    /// The caller's `tracestate`, kept unchanged.
    pub tracestate: Option<Arc<str>>,
}

impl fmt::Debug for FinishedSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FinishedSpan")
            .field("trace_id", &self.trace_id)
            .field("span_id", &self.span_id)
            .field("parent_span_id", &self.parent_span_id)
            .field("start_unix_nanos", &self.start_unix_nanos)
            .field("end_unix_nanos", &self.end_unix_nanos)
            .field("method", &self.method)
            .field("route", &self.route)
            .field("status", &self.status)
            .field("dropped", &self.dropped)
            .field("tracestate_len", &self.tracestate.as_ref().map(|s| s.len()))
            .finish()
    }
}

impl FinishedSpan {
    /// Makes a finished span of `context`, with `dropped` false.
    ///
    /// The ids and the `tracestate` come from the context. `method` that is not one of the nine
    /// standard names (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`, `HEAD`, `OPTIONS`, `TRACE`,
    /// `CONNECT`), also `OTHER`, becomes `_OTHER`. A `route` longer than 128 bytes is cut at a
    /// character boundary.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::{FinishedSpan, TraceContext};
    ///
    /// let ctx = TraceContext::new_root().child();
    /// let span = FinishedSpan::new(&ctx, 1, 2, Some("/orders"), Some(500), "POST");
    /// assert_eq!(span.parent_span_id, ctx.parent_span_id);
    /// assert_eq!(span.route.as_deref(), Some("/orders"));
    /// assert_eq!(span.status, Some(500));
    /// ```
    #[must_use]
    pub fn new(
        context: &TraceContext,
        start_unix_nanos: u64,
        end_unix_nanos: u64,
        route: Option<&str>,
        status: Option<u16>,
        method: &str,
    ) -> Self {
        Self::from_parts(
            context,
            start_unix_nanos,
            end_unix_nanos,
            route.map(str::to_owned),
            status,
            method,
        )
    }

    /// Like [`FinishedSpan::new`] but takes the route `String`, cuts it in place and so adds no
    /// copy on the request path.
    pub(crate) fn from_parts(
        context: &TraceContext,
        start_unix_nanos: u64,
        end_unix_nanos: u64,
        mut route: Option<String>,
        status: Option<u16>,
        method: &str,
    ) -> Self {
        if let Some(route) = route.as_mut() {
            cut_at_boundary(route, MAX_ROUTE);
        }
        Self {
            trace_id: context.trace_id,
            span_id: context.span_id,
            parent_span_id: context.parent_span_id,
            start_unix_nanos,
            end_unix_nanos,
            method: otlp_method(method),
            route,
            status,
            dropped: false,
            tracestate: context.tracestate_arc(),
        }
    }
}

/// Cuts `text` to at most `max` bytes at a character boundary.
fn cut_at_boundary(text: &mut String, max: usize) {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

/// Maps a method to one of the nine standard OTLP names, or `_OTHER`.
pub(crate) fn otlp_method(method: &str) -> &'static str {
    match method {
        "GET" => "GET",
        "POST" => "POST",
        "PUT" => "PUT",
        "PATCH" => "PATCH",
        "DELETE" => "DELETE",
        "HEAD" => "HEAD",
        "OPTIONS" => "OPTIONS",
        "TRACE" => "TRACE",
        "CONNECT" => "CONNECT",
        _ => "_OTHER",
    }
}

/// Nanoseconds since the Unix epoch: 0 before it, and `u64::MAX` when the value does not fit.
// The filter that reads the clock arrives with the next task of the slice.
#[allow(dead_code)]
pub(crate) fn unix_nanos(now: SystemTime) -> u64 {
    match now.duration_since(UNIX_EPOCH) {
        Ok(since) => u64::try_from(since.as_nanos()).unwrap_or(u64::MAX),
        Err(_) => 0,
    }
}

/// The end time of a span that started at `start` and ran for `elapsed`, saturating.
// The filter that reads the clock arrives with the next task of the slice.
#[allow(dead_code)]
pub(crate) fn end_nanos(start: u64, elapsed: Duration) -> u64 {
    start.saturating_add(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_before_epoch_gives_zero() {
        assert_eq!(unix_nanos(UNIX_EPOCH - Duration::from_secs(1)), 0);
    }

    #[test]
    fn nanos_past_u64_saturate() {
        let late = UNIX_EPOCH + Duration::from_nanos(u64::MAX) + Duration::from_secs(1);
        assert_eq!(unix_nanos(late), u64::MAX);
        assert_eq!(end_nanos(u64::MAX - 1, Duration::from_secs(10)), u64::MAX);
    }

    #[test]
    fn end_nanos_adds_the_elapsed_time() {
        assert_eq!(end_nanos(1_000, Duration::from_nanos(42)), 1_042);
        assert_eq!(
            unix_nanos(UNIX_EPOCH + Duration::from_nanos(1_700_000_000_000_000_000)),
            1_700_000_000_000_000_000
        );
    }
}
