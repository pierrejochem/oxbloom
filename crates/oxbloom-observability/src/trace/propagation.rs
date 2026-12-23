use async_trait::async_trait;
use oxbloom_http_client::{HttpClientError, Interceptor, Request};

use super::TraceContext;

/// An [`Interceptor`] that carries the trace context of the running request into an outgoing
/// `oxbloom-http-client` call.
///
/// Inside a request (or inside [`TraceContext::scope`]) it takes a child of the current
/// context, so the call has the trace id of the request and a new span id, and it sets the
/// `traceparent` header from it. A `tracestate` header is set only when the context has one;
/// otherwise a `tracestate` the caller set is removed. A `traceparent` the caller set is
/// replaced. The interceptor never forwards a header value it did not build from the context,
/// and header names are matched without regard to case.
///
/// Outside a request there is no context: the request is left exactly as it was, including
/// headers the caller set.
///
/// One call gets one new span id. A retry that runs inside the call (a `RetryingClient` below
/// the `InterceptedClient`) reuses it. A task started with `tokio::spawn` does not inherit the
/// context and sends no header; run it with [`TraceContext::scope`] to carry the context along.
///
/// The interceptor logs one `debug` event at target `oxbloom::trace` with the trace id, the
/// new span id (as the field `client_span_id`, because the JSON log format writes the span ids
/// of the request last under the keys `trace_id` and `span_id`) and the method. The URL and the header values are never logged.
///
/// Register it by hand; boot does not add it.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_http_client::{
///     HttpClient, HttpClientError, InterceptedClient, Request, Response,
/// };
/// use oxbloom_observability::{TraceContext, TracePropagation};
///
/// struct Echo;
///
/// #[async_trait::async_trait]
/// impl HttpClient for Echo {
///     async fn execute(&self, request: Request) -> Result<Response, HttpClientError> {
///         let sent = request.headers()["traceparent"].as_bytes().to_vec();
///         Ok(Response::new(http::StatusCode::OK, http::HeaderMap::new(), sent))
///     }
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), HttpClientError> {
/// let client = InterceptedClient::new(Arc::new(Echo)).with(Arc::new(TracePropagation::new()));
/// let context = TraceContext::new_root();
/// let trace_id = context.trace_id.to_string();
/// let response = context
///     .scope(async { client.execute(Request::get("https://api.example.test/")).await })
///     .await?;
/// assert!(response.text()?.starts_with(&format!("00-{trace_id}-")));
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct TracePropagation {
    _private: (),
}

impl TracePropagation {
    /// Creates the interceptor.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::TracePropagation;
    ///
    /// let _interceptor = TracePropagation::new();
    /// ```
    #[must_use]
    pub fn new() -> TracePropagation {
        TracePropagation { _private: () }
    }
}

#[async_trait]
impl Interceptor for TracePropagation {
    async fn before(&self, request: &mut Request) -> Result<(), HttpClientError> {
        let Some(current) = TraceContext::current() else {
            return Ok(());
        };
        let context = current.child();
        request.set_header("traceparent", &context.traceparent())?;
        match context.tracestate() {
            Some(state) => request.set_header("tracestate", state)?,
            None => {
                request.remove_header("tracestate");
            }
        }
        tracing::debug!(
            target: "oxbloom::trace",
            trace_id = %context.trace_id,
            client_span_id = %context.span_id,
            method = %request.method(),
            "trace context added to an outgoing request"
        );
        Ok(())
    }
}
