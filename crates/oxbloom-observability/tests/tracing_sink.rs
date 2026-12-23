//! The span sink of the tracing filter: what a sampled request hands over, and when. These
//! tests install no subscriber and read no log, so they share one binary with nothing else.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::HeaderValue;
use oxbloom_observability::{FinishedSpan, SpanSink, TraceContext, TracingFilter};
use oxbloom_web::{App, HttpMethod, Request, Route};

const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const PARENT: &str = "00f067aa0ba902b7";
const SAMPLED: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
const UNSAMPLED: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00";

/// A sink that keeps every span it gets.
#[derive(Default)]
struct Recorder(Mutex<Vec<FinishedSpan>>);

impl Recorder {
    fn spans(&self) -> Vec<FinishedSpan> {
        self.0.lock().unwrap().clone()
    }

    fn only(&self) -> FinishedSpan {
        let spans = self.spans();
        assert_eq!(spans.len(), 1, "{spans:?}");
        spans.into_iter().next().unwrap()
    }
}

impl SpanSink for Recorder {
    fn finish(&self, span: FinishedSpan) {
        self.0.lock().unwrap().push(span);
    }
}

fn boom() -> &'static str {
    panic!("handler boom")
}

fn app(filter: TracingFilter) -> App {
    App::new()
        .filter(filter)
        .route(Route::new(HttpMethod::Get, "/users/{id}", |_| async {
            TraceContext::current()
                .map(|c| c.traceparent())
                .unwrap_or_default()
        }))
        .unwrap()
        .route(Route::new(HttpMethod::Get, "/boom", |_| async { boom() }))
        .unwrap()
        .route(Route::new(HttpMethod::Get, "/slow", |_| async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            "late"
        }))
        .unwrap()
        .route(Route::new(HttpMethod::Get, "/yield", |_| async {
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            TraceContext::current()
                .map(|c| c.traceparent())
                .unwrap_or_default()
        }))
        .unwrap()
}

fn sinked() -> (Arc<Recorder>, TracingFilter) {
    let recorder = Arc::new(Recorder::default());
    let sink: Arc<dyn SpanSink> = recorder.clone();
    (recorder, TracingFilter::new().with_sink(sink))
}

fn get(path: &str, headers: &[(&'static str, &str)]) -> Request {
    let mut req = Request::new(HttpMethod::Get, path);
    for (name, value) in headers {
        req.headers
            .append(*name, HeaderValue::from_str(value).unwrap());
    }
    req
}

#[tokio::test(flavor = "current_thread")]
async fn a_sampled_request_hands_one_span_with_the_handler_context() {
    let (recorder, filter) = sinked();
    let app = app(filter);
    let res = app
        .handle(get(
            "/users/7",
            &[("traceparent", SAMPLED), ("tracestate", "vendor=abc")],
        ))
        .await;
    assert_eq!(res.status().as_u16(), 200);
    let seen = TraceContext::parse_traceparent(core::str::from_utf8(res.body()).unwrap()).unwrap();
    let span = recorder.only();
    assert_eq!(span.trace_id, seen.trace_id);
    assert_eq!(span.span_id, seen.span_id);
    assert_eq!(span.trace_id.to_string(), TRACE);
    assert_eq!(
        span.parent_span_id.map(|p| p.to_string()).as_deref(),
        Some(PARENT)
    );
    assert_eq!(span.method, "GET");
    assert_eq!(span.route.as_deref(), Some("/users/{id}"));
    assert_eq!(span.status, Some(200));
    assert!(!span.dropped);
    assert!(span.start_unix_nanos > 0);
    assert!(span.start_unix_nanos <= span.end_unix_nanos);
    assert_eq!(span.tracestate.as_deref(), Some("vendor=abc"));
}

#[tokio::test(flavor = "current_thread")]
async fn an_unsampled_request_hands_nothing() {
    let (recorder, filter) = sinked();
    let app = app(filter);
    let res = app
        .handle(get("/users/7", &[("traceparent", UNSAMPLED)]))
        .await;
    assert_eq!(res.status().as_u16(), 200);
    assert!(recorder.spans().is_empty());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_dropped_request_hands_a_span_marked_dropped_without_status() {
    let (recorder, filter) = sinked();
    let app = app(filter);
    let cancelled = tokio::time::timeout(
        Duration::from_secs(1),
        app.handle(get("/slow", &[("traceparent", SAMPLED)])),
    )
    .await;
    assert!(cancelled.is_err());
    let span = recorder.only();
    assert!(span.dropped);
    assert_eq!(span.status, None);
    assert_eq!(span.route.as_deref(), Some("/slow"));
    assert!(span.start_unix_nanos <= span.end_unix_nanos);
}

#[tokio::test(flavor = "current_thread")]
async fn an_unmatched_request_has_no_route_and_status_404() {
    let (recorder, filter) = sinked();
    let app = app(filter);
    let res = app
        .handle(get("/nope/9", &[("traceparent", SAMPLED)]))
        .await;
    assert_eq!(res.status().as_u16(), 404);
    let span = recorder.only();
    assert_eq!(span.route, None);
    assert_eq!(span.status, Some(404));
    assert!(!span.dropped);
}

#[tokio::test(flavor = "current_thread")]
async fn a_panicking_handler_hands_a_span_with_500() {
    let (recorder, filter) = sinked();
    let app = app(filter);
    let res = app.handle(get("/boom", &[("traceparent", SAMPLED)])).await;
    assert_eq!(res.status().as_u16(), 500);
    let span = recorder.only();
    assert_eq!(span.status, Some(500));
    assert_eq!(span.route.as_deref(), Some("/boom"));
    assert!(!span.dropped);
}

#[tokio::test(flavor = "current_thread")]
async fn a_custom_method_is_handed_as_otlp_other() {
    let (recorder, filter) = sinked();
    let app = app(filter);
    let mut req = Request::new(HttpMethod::Other("BREW-secret".into()), "/users/1");
    req.headers
        .append("traceparent", HeaderValue::from_static(SAMPLED));
    app.handle(req).await;
    assert_eq!(recorder.only().method, "_OTHER");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_hand_one_span_each() {
    let (recorder, filter) = sinked();
    let app = Arc::new(app(filter));
    let mut tasks = Vec::new();
    for i in 1..=100_u64 {
        let app = Arc::clone(&app);
        let trace = format!("{i:032x}");
        let header = format!("00-{trace}-{i:016x}-01");
        tasks.push(tokio::spawn(async move {
            app.handle(get("/yield", &[("traceparent", &header)])).await;
            trace
        }));
    }
    let mut traces = HashSet::new();
    for task in tasks {
        traces.insert(task.await.unwrap());
    }
    let spans = recorder.spans();
    assert_eq!(spans.len(), 100);
    let span_ids: HashSet<String> = spans.iter().map(|s| s.span_id.to_string()).collect();
    assert_eq!(span_ids.len(), 100);
    let seen: HashSet<String> = spans.iter().map(|s| s.trace_id.to_string()).collect();
    assert_eq!(seen, traces);
}

#[test]
fn debug_shows_whether_a_sink_is_set() {
    let (_recorder, filter) = sinked();
    assert_eq!(
        format!("{filter:?}"),
        "TracingFilter { trust_incoming: true, sink: true }"
    );
    assert_eq!(
        format!("{:?}", TracingFilter::with_trust_incoming(false)),
        "TracingFilter { trust_incoming: false, sink: false }"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn without_a_sink_nothing_changes() {
    let (recorder, with) = sinked();
    let plain = app(TracingFilter::new());
    let sinked = app(with);
    for path in ["/users/3", "/nope", "/boom"] {
        let a = plain.handle(get(path, &[])).await;
        let b = sinked.handle(get(path, &[])).await;
        assert_eq!(a.status(), b.status(), "{path}");
        assert_eq!(a.headers(), b.headers(), "{path}");
    }
    assert_eq!(recorder.spans().len(), 3);
}
