//! The request timer filter for `oxbloom-web` applications.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Instant;

use oxbloom_web::{Filter, HttpMethod, MatchSlot, Next, Request, Response, order};

use crate::{MeterRegistry, Tags};

/// The timer of every request.
const REQUESTS: &str = "http.server.requests";
/// The gauge of the requests in progress.
const ACTIVE: &str = "http.server.requests.active";
/// The `uri` tag of a request that matched no route.
const UNMATCHED: &str = "UNMATCHED";

/// A [`Filter`] that times every request in the timer `http.server.requests` and counts the
/// requests in progress in the gauge `http.server.requests.active`.
///
/// The timer has the tags `method`, `status` (the exact code), `outcome` (`INFORMATIONAL`,
/// `SUCCESS`, `REDIRECTION`, `CLIENT_ERROR` or `SERVER_ERROR`) and `uri`. The `uri` is the
/// pattern of the matched route, such as `/users/{id}`, or the fixed text `UNMATCHED` when no
/// route matched. A method other than the nine standard ones is tagged `OTHER`. The raw path,
/// the query string, header values and the client address never become a tag value, so the
/// number of series stays bounded by the routes.
///
/// A request whose future is dropped before a response exists, for example because the client
/// went away, is recorded with `status` `0` and `outcome` `UNKNOWN`, and it leaves the gauge
/// as it found it.
///
/// The filter takes the slot [`order::METRICS`] (-500), the outermost one, so it measures the
/// request log, CORS, error handling, the security chain and the handler. A panic in the handler
/// is answered with a 500 by the error handling inside it and is recorded as that 500, with the
/// route's pattern.
///
/// Over the registry's limits the requests are still answered as usual; they are only not
/// exported.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_observability::{MeterRegistry, MetricsFilter};
/// use oxbloom_web::{App, HttpMethod, Request, Route};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let registry = Arc::new(MeterRegistry::default());
/// let app = App::new()
///     .filter(MetricsFilter::new(Arc::clone(&registry)))
///     .route(Route::new(HttpMethod::Get, "/users/{id}", |_| async { "user" }))?;
/// app.handle(Request::new(HttpMethod::Get, "/users/42")).await;
/// let uri = [("uri".to_owned(), "/users/{id}".to_owned())];
/// let view = registry.describe("http.server.requests", &uri).expect("one request was timed");
/// assert_eq!(view.measurements[0].value, 1.0);
/// # Ok(())
/// # }
/// ```
pub struct MetricsFilter {
    registry: Arc<MeterRegistry>,
    active: Arc<AtomicI64>,
}

impl MetricsFilter {
    /// Creates a filter that records into `registry` and registers the gauge
    /// `http.server.requests.active` there.
    ///
    /// This never panics. When the registry already holds a gauge of that name, for example from
    /// a second filter on the same registry, the first gauge stays and this filter's requests in
    /// progress are not exported; its timings still are. When the name is taken by a meter of
    /// another kind, a warning is logged and the gauge is not exported.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    /// use oxbloom_observability::{MeterRegistry, MetricsFilter};
    /// use oxbloom_web::{Filter, order};
    ///
    /// let registry = Arc::new(MeterRegistry::default());
    /// let filter = MetricsFilter::new(Arc::clone(&registry));
    /// assert_eq!(filter.order(), order::METRICS);
    /// let active = registry.describe("http.server.requests.active", &[]).expect("registered");
    /// assert_eq!(active.measurements[0].value, 0.0);
    /// ```
    pub fn new(registry: Arc<MeterRegistry>) -> MetricsFilter {
        let active = Arc::new(AtomicI64::new(0));
        let shared = Arc::clone(&active);
        // The names are fixed and valid, so a conflict with another meter is the only error.
        let _ = registry.describe_meter(REQUESTS, "Duration of HTTP server requests.", None);
        let _ = registry.describe_meter(ACTIVE, "HTTP server requests in progress.", None);
        let registered = registry.gauge_fn(ACTIVE, Tags::none(), move || {
            shared.load(Ordering::Relaxed) as f64
        });
        if registered.is_err() {
            tracing::warn!(
                target: "oxbloom::observability",
                "The gauge of the HTTP requests in progress is not exported, because its name is taken by another meter."
            );
        }
        MetricsFilter { registry, active }
    }
}

/// A request in progress. It decrements the gauge and records the timer when it drops, which
/// also happens when the request future is dropped or unwinds.
struct InFlight<'a> {
    filter: &'a MetricsFilter,
    method: &'static str,
    slot: MatchSlot,
    status: Option<u16>,
    started: Instant,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.filter.active.fetch_sub(1, Ordering::Relaxed);
        let elapsed = self.started.elapsed();
        let pattern = self.slot.get();
        let uri = pattern.as_deref().unwrap_or(UNMATCHED);
        let (status, outcome) = match self.status {
            Some(code) => (code.to_string(), outcome(code)),
            None => ("0".to_owned(), "UNKNOWN"),
        };
        let tags = Tags::of([
            ("method", self.method),
            ("outcome", outcome),
            ("status", status.as_str()),
            ("uri", uri),
        ]);
        // A conflict with a meter of another kind records nothing; the response is unchanged.
        if let Ok(timer) = self.filter.registry.timer(REQUESTS, tags) {
            timer.record(elapsed);
        }
    }
}

/// The `method` tag. A custom method token comes from the client and is never a tag value.
fn method_tag(method: &HttpMethod) -> &'static str {
    match method {
        HttpMethod::Get => "GET",
        HttpMethod::Post => "POST",
        HttpMethod::Put => "PUT",
        HttpMethod::Patch => "PATCH",
        HttpMethod::Delete => "DELETE",
        HttpMethod::Head => "HEAD",
        HttpMethod::Options => "OPTIONS",
        HttpMethod::Trace => "TRACE",
        HttpMethod::Connect => "CONNECT",
        HttpMethod::Other(_) => "OTHER",
    }
}

/// The `outcome` tag of a status code.
fn outcome(code: u16) -> &'static str {
    match code {
        100..=199 => "INFORMATIONAL",
        200..=299 => "SUCCESS",
        300..=399 => "REDIRECTION",
        400..=499 => "CLIENT_ERROR",
        500..=599 => "SERVER_ERROR",
        _ => "UNKNOWN",
    }
}

#[async_trait::async_trait]
impl Filter for MetricsFilter {
    async fn filter(&self, mut req: Request, next: Next<'_>) -> Response {
        let slot = MatchSlot::new();
        req.extensions_mut().insert(slot.clone());
        self.active.fetch_add(1, Ordering::Relaxed);
        let mut in_flight = InFlight {
            filter: self,
            method: method_tag(&req.method),
            slot,
            status: None,
            started: Instant::now(),
        };
        let res = next.run(req).await;
        in_flight.status = Some(res.status().as_u16());
        res
    }

    fn order(&self) -> i32 {
        order::METRICS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_covers_every_class_and_the_edges() {
        assert_eq!(outcome(100), "INFORMATIONAL");
        assert_eq!(outcome(199), "INFORMATIONAL");
        assert_eq!(outcome(200), "SUCCESS");
        assert_eq!(outcome(299), "SUCCESS");
        assert_eq!(outcome(300), "REDIRECTION");
        assert_eq!(outcome(399), "REDIRECTION");
        assert_eq!(outcome(400), "CLIENT_ERROR");
        assert_eq!(outcome(499), "CLIENT_ERROR");
        assert_eq!(outcome(500), "SERVER_ERROR");
        assert_eq!(outcome(599), "SERVER_ERROR");
        assert_eq!(outcome(0), "UNKNOWN");
        assert_eq!(outcome(99), "UNKNOWN");
        assert_eq!(outcome(600), "UNKNOWN");
        assert_eq!(outcome(999), "UNKNOWN");
    }

    #[test]
    fn custom_methods_are_other() {
        assert_eq!(method_tag(&HttpMethod::Other("GET".into())), "OTHER");
        assert_eq!(method_tag(&HttpMethod::Other("brew".into())), "OTHER");
        assert_eq!(method_tag(&HttpMethod::Get), "GET");
    }
}
