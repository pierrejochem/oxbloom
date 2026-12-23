//! The request timer filter: tags, cancellation, panics and the bounds on series.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use http::{HeaderValue, StatusCode};
use oxbloom_observability::{Limits, MeterRegistry, MetricsFilter, Tags};
use oxbloom_web::{
    App, Filter, HttpError, HttpMethod, MatchSlot, Next, Request, Response, Route, order,
};

const REQUESTS: &str = "http.server.requests";
const ACTIVE: &str = "http.server.requests.active";

/// Builds an app with the filter and a few routes.
fn app(registry: &Arc<MeterRegistry>) -> App {
    App::new()
        .filter(MetricsFilter::new(Arc::clone(registry)))
        .route(Route::new(HttpMethod::Get, "/users/{id}", |_| async {
            "user"
        }))
        .unwrap()
        .route(Route::new(HttpMethod::Get, "/moved", |_| async {
            (StatusCode::FOUND, "moved")
        }))
        .unwrap()
        .route(Route::new(HttpMethod::Get, "/conflict", |_| async {
            Err::<&'static str, _>(HttpError::new(StatusCode::CONFLICT))
        }))
        .unwrap()
        .route(Route::new(HttpMethod::Get, "/boom", |_| async { boom() }))
        .unwrap()
}

fn boom() -> &'static str {
    panic!("handler boom")
}

/// The number of recorded requests over the series whose tags contain every pair.
fn count(registry: &MeterRegistry, tags: &[(&str, &str)]) -> f64 {
    let filter: Vec<(String, String)> = tags
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    registry
        .describe(REQUESTS, &filter)
        .map_or(0.0, |view| view.measurements[0].value)
}

/// The distinct values of one tag key of the request timer.
fn tag_values(registry: &MeterRegistry, key: &str) -> Vec<String> {
    registry
        .describe(REQUESTS, &[])
        .expect("the timer exists")
        .available_tags
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, values)| values)
        .unwrap_or_default()
}

fn active(registry: &MeterRegistry) -> f64 {
    registry
        .describe(ACTIVE, &[])
        .expect("the active gauge exists")
        .measurements[0]
        .value
}

#[test]
fn filter_takes_the_metrics_order() {
    let filter = MetricsFilter::new(Arc::new(MeterRegistry::default()));
    assert_eq!(filter.order(), order::METRICS);
}

#[tokio::test]
async fn matched_route_is_tagged_with_its_pattern_and_status() {
    let registry = Arc::new(MeterRegistry::default());
    let app = app(&registry);
    let res = app.handle(Request::new(HttpMethod::Get, "/users/42")).await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.body(), "user");
    let tags = [
        ("method", "GET"),
        ("status", "200"),
        ("outcome", "SUCCESS"),
        ("uri", "/users/{id}"),
    ];
    assert_eq!(count(&registry, &tags), 1.0);
    assert_eq!(registry.series_count(REQUESTS), 1);
    assert_eq!(tag_values(&registry, "uri"), ["/users/{id}"]);
}

#[tokio::test]
async fn unmatched_paths_share_one_unmatched_series() {
    let registry = Arc::new(MeterRegistry::default());
    let app = app(&registry);
    for i in 0..10_000 {
        let res = app
            .handle(Request::new(HttpMethod::Get, format!("/nope/{i}/x{i}")))
            .await;
        assert_eq!(res.status(), 404);
    }
    assert_eq!(registry.series_count(REQUESTS), 1);
    let tags = [
        ("uri", "UNMATCHED"),
        ("status", "404"),
        ("outcome", "CLIENT_ERROR"),
    ];
    assert_eq!(count(&registry, &tags), 10_000.0);
    // One matched route adds one series: the routes plus one `UNMATCHED` series.
    app.handle(Request::new(HttpMethod::Get, "/users/1")).await;
    assert_eq!(registry.series_count(REQUESTS), 2);
    assert!(!registry.render_prometheus().contains("/nope"));
}

#[tokio::test]
async fn method_405_keeps_the_pattern() {
    let registry = Arc::new(MeterRegistry::default());
    let app = app(&registry);
    let res = app.handle(Request::new(HttpMethod::Post, "/users/7")).await;
    assert_eq!(res.status(), 405);
    let tags = [
        ("method", "POST"),
        ("status", "405"),
        ("outcome", "CLIENT_ERROR"),
        ("uri", "/users/{id}"),
    ];
    assert_eq!(count(&registry, &tags), 1.0);
}

#[tokio::test]
async fn panicking_handler_keeps_the_pattern_and_is_a_500_server_error() {
    let registry = Arc::new(MeterRegistry::default());
    let app = app(&registry);
    let res = app.handle(Request::new(HttpMethod::Get, "/boom")).await;
    assert_eq!(res.status(), 500);
    let tags = [
        ("status", "500"),
        ("outcome", "SERVER_ERROR"),
        ("uri", "/boom"),
    ];
    assert_eq!(count(&registry, &tags), 1.0);
    assert_eq!(count(&registry, &[]), 1.0);
    assert_eq!(active(&registry), 0.0);
}

#[tokio::test]
async fn error_response_from_a_matched_route_keeps_the_pattern() {
    let registry = Arc::new(MeterRegistry::default());
    let app = app(&registry);
    let res = app.handle(Request::new(HttpMethod::Get, "/conflict")).await;
    assert_eq!(res.status(), 409);
    let tags = [
        ("status", "409"),
        ("outcome", "CLIENT_ERROR"),
        ("uri", "/conflict"),
    ];
    assert_eq!(count(&registry, &tags), 1.0);
}

#[tokio::test]
async fn three_xx_handler_is_redirection() {
    let registry = Arc::new(MeterRegistry::default());
    let app = app(&registry);
    let res = app.handle(Request::new(HttpMethod::Get, "/moved")).await;
    assert_eq!(res.status(), 302);
    let tags = [
        ("status", "302"),
        ("outcome", "REDIRECTION"),
        ("uri", "/moved"),
    ];
    assert_eq!(count(&registry, &tags), 1.0);
}

#[tokio::test]
async fn outcome_follows_the_status_class() {
    let registry = Arc::new(MeterRegistry::default());
    let mut app = App::new().filter(MetricsFilter::new(Arc::clone(&registry)));
    let codes = [101u16, 204, 301, 418, 503];
    for code in codes {
        let status = StatusCode::from_u16(code).unwrap();
        app = app
            .route(Route::new(
                HttpMethod::Get,
                format!("/s{code}"),
                move |_| async move { (status, "") },
            ))
            .unwrap();
    }
    for code in codes {
        let res = app
            .handle(Request::new(HttpMethod::Get, format!("/s{code}")))
            .await;
        assert_eq!(res.status().as_u16(), code);
    }
    for (code, outcome) in [
        ("101", "INFORMATIONAL"),
        ("204", "SUCCESS"),
        ("301", "REDIRECTION"),
        ("418", "CLIENT_ERROR"),
        ("503", "SERVER_ERROR"),
    ] {
        let tags = [("status", code), ("outcome", outcome)];
        assert_eq!(count(&registry, &tags), 1.0, "{code}");
    }
}

#[tokio::test]
async fn unknown_method_is_other() {
    let registry = Arc::new(MeterRegistry::default());
    let app = app(&registry);
    for token in ["BREW", "GET", "get", "X-SECRET-TOKEN"] {
        let method = HttpMethod::Other(token.to_owned());
        app.handle(Request::new(method.clone(), "/users/1")).await;
        app.handle(Request::new(method, "/nowhere")).await;
    }
    assert_eq!(tag_values(&registry, "method"), ["OTHER"]);
    assert_eq!(count(&registry, &[("method", "OTHER")]), 8.0);
    let text = registry.render_prometheus();
    assert!(!text.contains("BREW"), "{text}");
    assert!(!text.contains("SECRET"), "{text}");
    for method in [
        HttpMethod::Get,
        HttpMethod::Post,
        HttpMethod::Put,
        HttpMethod::Patch,
        HttpMethod::Delete,
        HttpMethod::Head,
        HttpMethod::Options,
        HttpMethod::Trace,
        HttpMethod::Connect,
    ] {
        app.handle(Request::new(method, "/users/1")).await;
    }
    let mut methods = tag_values(&registry, "method");
    methods.sort();
    assert_eq!(
        methods,
        [
            "CONNECT", "DELETE", "GET", "HEAD", "OPTIONS", "OTHER", "PATCH", "POST", "PUT", "TRACE"
        ]
    );
}

#[tokio::test]
async fn query_string_and_headers_never_become_tag_values() {
    let registry = Arc::new(MeterRegistry::default());
    let app = app(&registry);
    for path in [
        "/users/secret-path-1",
        "/secret-path-2",
        "/users/a?secret=x",
    ] {
        let mut req = Request::new(HttpMethod::Get, path);
        req.query = Some("token=secret-query".into());
        req.headers
            .insert("x-forwarded-for", HeaderValue::from_static("203.0.113.9"));
        req.headers.insert(
            "authorization",
            HeaderValue::from_static("Bearer secret-token"),
        );
        req.headers
            .insert("x-note", HeaderValue::from_static("secret-header"));
        app.handle_from(req, "198.51.100.7:4000".parse().ok()).await;
    }
    let text = registry.render_prometheus();
    for leak in ["secret", "token", "203.0.113.9", "198.51.100.7", "Bearer"] {
        assert!(!text.contains(leak), "{leak}: {text}");
    }
    let samples = common::parse_exposition(&text);
    for sample in samples.iter().filter(|s| s.name.starts_with("http_server")) {
        for (key, value) in &sample.labels {
            let allowed = match key.as_str() {
                "method" => value == "GET",
                "status" => value == "200" || value == "404",
                "outcome" => value == "SUCCESS" || value == "CLIENT_ERROR",
                "uri" => value == "/users/{id}" || value == "UNMATCHED",
                "le" => true,
                _ => false,
            };
            assert!(allowed, "{key}={value}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn dropped_future_records_the_timer_and_restores_the_active_gauge() {
    let registry = Arc::new(MeterRegistry::default());
    let seen = Arc::new(AtomicU64::new(u64::MAX));
    let probe = Arc::clone(&registry);
    let in_handler = Arc::clone(&seen);
    let app = App::new()
        .filter(MetricsFilter::new(Arc::clone(&registry)))
        .route(Route::new(HttpMethod::Get, "/slow/{id}", move |_| {
            let probe = Arc::clone(&probe);
            let in_handler = Arc::clone(&in_handler);
            async move {
                in_handler.store(active(&probe) as u64, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(3600)).await;
                "late"
            }
        }))
        .unwrap();
    let outcome = tokio::time::timeout(
        Duration::from_millis(50),
        app.handle(Request::new(HttpMethod::Get, "/slow/1")),
    )
    .await;
    assert!(outcome.is_err(), "the request should have been cancelled");
    assert_eq!(seen.load(Ordering::SeqCst), 1, "one request was in flight");
    let tags = [
        ("method", "GET"),
        ("status", "0"),
        ("outcome", "UNKNOWN"),
        ("uri", "/slow/{id}"),
    ];
    assert_eq!(count(&registry, &tags), 1.0);
    assert_eq!(count(&registry, &[]), 1.0);
    assert_eq!(active(&registry), 0.0);
}

#[tokio::test]
async fn active_gauge_is_zero_when_idle() {
    let registry = Arc::new(MeterRegistry::default());
    let app = app(&registry);
    assert_eq!(active(&registry), 0.0);
    app.handle(Request::new(HttpMethod::Get, "/users/1")).await;
    app.handle(Request::new(HttpMethod::Get, "/boom")).await;
    app.handle(Request::new(HttpMethod::Get, "/missing")).await;
    assert_eq!(active(&registry), 0.0);
    assert_eq!(count(&registry, &[]), 3.0);
}

#[tokio::test]
async fn two_filters_on_one_registry_do_not_panic() {
    let registry = Arc::new(MeterRegistry::default());
    let first = MetricsFilter::new(Arc::clone(&registry));
    let second = MetricsFilter::new(Arc::clone(&registry));
    let app = App::new()
        .filter(first)
        .route(Route::new(HttpMethod::Get, "/a", |_| async { "a" }))
        .unwrap();
    let other = App::new()
        .filter(second)
        .route(Route::new(HttpMethod::Get, "/b", |_| async { "b" }))
        .unwrap();
    assert_eq!(
        app.handle(Request::new(HttpMethod::Get, "/a"))
            .await
            .status(),
        200
    );
    assert_eq!(
        other
            .handle(Request::new(HttpMethod::Get, "/b"))
            .await
            .status(),
        200
    );
    assert_eq!(count(&registry, &[("uri", "/a")]), 1.0);
    assert_eq!(count(&registry, &[("uri", "/b")]), 1.0);
    assert_eq!(active(&registry), 0.0);
}

#[tokio::test]
async fn conflicting_meters_neither_panic_nor_change_the_response() {
    let registry = Arc::new(MeterRegistry::default());
    registry.counter(REQUESTS, Tags::none()).unwrap();
    registry.counter(ACTIVE, Tags::none()).unwrap();
    let app = App::new()
        .filter(MetricsFilter::new(Arc::clone(&registry)))
        .route(Route::new(HttpMethod::Get, "/a", |_| async { "a" }))
        .unwrap();
    let res = app.handle(Request::new(HttpMethod::Get, "/a")).await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.body(), "a");
    assert_eq!(registry.series_count(REQUESTS), 1);
}

#[tokio::test]
async fn series_limit_refusals_keep_the_response() {
    let registry = Arc::new(MeterRegistry::with_limits(Limits {
        max_series: 1,
        ..Limits::default()
    }));
    let app = app(&registry);
    assert_eq!(
        app.handle(Request::new(HttpMethod::Get, "/users/1"))
            .await
            .status(),
        200
    );
    assert_eq!(
        app.handle(Request::new(HttpMethod::Get, "/moved"))
            .await
            .status(),
        302
    );
    assert_eq!(
        app.handle(Request::new(HttpMethod::Get, "/boom"))
            .await
            .status(),
        500
    );
    assert_eq!(registry.series_count(REQUESTS), 1);
    assert!(registry.dropped() >= 2);
    assert_eq!(active(&registry), 0.0);
}

/// A filter that panics on every request.
struct Boom;

#[async_trait::async_trait]
impl Filter for Boom {
    async fn filter(&self, _req: Request, _next: Next<'_>) -> Response {
        panic!("filter boom")
    }
}

#[tokio::test]
async fn panic_outside_the_error_handling_is_unknown_and_restores_the_gauge() {
    // Between the metrics filter and the error handling, a panic unwinds through the metrics
    // filter; the outermost catch answers 500, but no response reached the metrics filter.
    let registry = Arc::new(MeterRegistry::default());
    let app = app(&registry).filter_ordered(order::METRICS + 50, Boom);
    let res = app.handle(Request::new(HttpMethod::Get, "/users/1")).await;
    assert_eq!(res.status(), 500);
    let tags = [
        ("status", "0"),
        ("outcome", "UNKNOWN"),
        ("uri", "UNMATCHED"),
    ];
    assert_eq!(count(&registry, &tags), 1.0);
    assert_eq!(active(&registry), 0.0);
}

/// A filter that attaches a slot, keeps it for the test and runs the rest of the chain.
struct SlotProbe(Arc<std::sync::Mutex<Option<MatchSlot>>>);

#[async_trait::async_trait]
impl Filter for SlotProbe {
    async fn filter(&self, mut req: Request, next: Next<'_>) -> Response {
        *self.0.lock().unwrap() = Some(MatchSlot::attach(&mut req));
        next.run(req).await
    }
}

/// Runs one request through a probe at `probe_order` and checks both the probe's slot and the
/// timer's `uri` tag.
async fn probe_and_metrics_share_the_pattern(probe_order: i32) {
    let registry = Arc::new(MeterRegistry::default());
    let kept = Arc::new(std::sync::Mutex::new(None));
    let app = app(&registry).filter_ordered(probe_order, SlotProbe(Arc::clone(&kept)));
    let res = app.handle(Request::new(HttpMethod::Get, "/users/42")).await;
    assert_eq!(res.status(), 200);
    let slot = kept.lock().unwrap().clone().expect("the probe ran");
    assert_eq!(slot.get().as_deref(), Some("/users/{id}"));
    let tags = [("uri", "/users/{id}"), ("status", "200")];
    assert_eq!(count(&registry, &tags), 1.0);
    assert_eq!(tag_values(&registry, "uri"), ["/users/{id}"]);
}

#[tokio::test]
async fn a_slot_attached_inside_the_metrics_filter_is_shared() {
    probe_and_metrics_share_the_pattern(0).await;
}

#[tokio::test]
async fn a_slot_attached_outside_the_metrics_filter_is_shared() {
    probe_and_metrics_share_the_pattern(order::METRICS - 10).await;
}
