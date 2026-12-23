//! The tracing filter: the span `http.request`, its fields, the task-local context, trust,
//! cancellation and concurrency. This test has its own test binary because it captures spans:
//! every test installs its subscriber before the first span, and nothing here installs the
//! global subscriber.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::{HeaderValue, StatusCode};
use oxbloom_observability::{MeterRegistry, MetricsFilter, TraceContext, TracingFilter};
use oxbloom_web::{App, Filter, HttpMethod, Request, RequestLogFilter, Response, Route, order};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::DefaultGuard;
use tracing::{Dispatch, Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const PARENT: &str = "00f067aa0ba902b7";
const VALID: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

/// One captured span.
#[derive(Clone, Debug)]
struct SpanRecord {
    id: u64,
    name: &'static str,
    level: Level,
    target: String,
    fields: BTreeMap<String, String>,
    closed: bool,
}

/// One captured event and the names of the spans around it, innermost first.
#[derive(Clone, Debug)]
struct EventRecord {
    target: String,
    scope: Vec<&'static str>,
}

#[derive(Default)]
struct State {
    spans: Vec<SpanRecord>,
    events: Vec<EventRecord>,
}

/// A layer that keeps every span with its recorded fields and every event with its scope.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<State>>);

impl Capture {
    fn requests(&self) -> Vec<SpanRecord> {
        let state = self.0.lock().unwrap();
        state
            .spans
            .iter()
            .filter(|s| s.name == "http.request")
            .cloned()
            .collect()
    }

    fn only_request(&self) -> SpanRecord {
        let requests = self.requests();
        assert_eq!(requests.len(), 1, "{requests:?}");
        requests.into_iter().next().unwrap()
    }

    fn events(&self) -> Vec<EventRecord> {
        self.0.lock().unwrap().events.clone()
    }

    fn all_values(&self) -> Vec<String> {
        let state = self.0.lock().unwrap();
        state
            .spans
            .iter()
            .flat_map(|s| s.fields.values().cloned())
            .collect()
    }

    fn dispatch(&self) -> Dispatch {
        Dispatch::new(tracing_subscriber::registry().with(self.clone()))
    }
}

struct Fields<'a>(&'a mut BTreeMap<String, String>);

impl Visit for Fields<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Capture {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, _ctx: Context<'_, S>) {
        let mut fields = BTreeMap::new();
        attrs.record(&mut Fields(&mut fields));
        let meta = attrs.metadata();
        self.0.lock().unwrap().spans.push(SpanRecord {
            id: id.into_u64(),
            name: meta.name(),
            level: *meta.level(),
            target: meta.target().to_owned(),
            fields,
            closed: false,
        });
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _ctx: Context<'_, S>) {
        let mut state = self.0.lock().unwrap();
        // Ids are reused after a close, so the newest open span with the id is the one.
        if let Some(span) = state
            .spans
            .iter_mut()
            .rev()
            .find(|s| s.id == id.into_u64() && !s.closed)
        {
            values.record(&mut Fields(&mut span.fields));
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let scope = ctx
            .event_scope(event)
            .map(|scope| scope.map(|span| span.name()).collect())
            .unwrap_or_default();
        self.0.lock().unwrap().events.push(EventRecord {
            target: event.metadata().target().to_owned(),
            scope,
        });
    }

    fn on_close(&self, id: Id, _ctx: Context<'_, S>) {
        let mut state = self.0.lock().unwrap();
        if let Some(span) = state
            .spans
            .iter_mut()
            .rev()
            .find(|s| s.id == id.into_u64() && !s.closed)
        {
            span.closed = true;
        }
    }
}

/// Installs a capturing subscriber on this thread.
fn capture() -> (Capture, DefaultGuard) {
    let capture = Capture::default();
    let guard = tracing::dispatcher::set_default(&capture.dispatch());
    (capture, guard)
}

/// The context the handler sees, as `traceparent|parent span id|tracestate`.
fn current_text() -> String {
    match TraceContext::current() {
        Some(ctx) => format!(
            "{}|{}|{}",
            ctx.traceparent(),
            ctx.parent_span_id
                .map(|p| p.to_string())
                .unwrap_or_default(),
            ctx.tracestate().unwrap_or_default()
        ),
        None => "none".to_owned(),
    }
}

fn boom() -> &'static str {
    panic!("handler boom")
}

fn app(filter: TracingFilter) -> App {
    App::new()
        .filter(filter)
        .route(Route::new(HttpMethod::Get, "/users/{id}", |_| async {
            current_text()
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
            current_text()
        }))
        .unwrap()
}

fn get(path: &str, headers: &[(&'static str, &str)]) -> Request {
    let mut req = Request::new(HttpMethod::Get, path);
    for (name, value) in headers {
        req.headers
            .append(*name, HeaderValue::from_str(value).unwrap());
    }
    req
}

/// The handler's view split into `(traceparent, parent span id, tracestate)`.
fn seen(res: &Response) -> (String, String, String) {
    let body = String::from_utf8(res.body().to_vec()).unwrap();
    let mut parts = body.splitn(3, '|').map(str::to_owned);
    (
        parts.next().unwrap(),
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    )
}

fn field<'a>(span: &'a SpanRecord, name: &str) -> &'a str {
    span.fields
        .get(name)
        .unwrap_or_else(|| panic!("no field {name}: {span:?}"))
}

fn keys(span: &SpanRecord) -> Vec<&str> {
    span.fields.keys().map(String::as_str).collect()
}

#[tokio::test(flavor = "current_thread")]
async fn a_valid_traceparent_is_continued_with_a_new_span_id() {
    let (capture, _guard) = capture();
    let app = app(TracingFilter::new());
    let res = app.handle(get("/users/1", &[("traceparent", VALID)])).await;
    let (traceparent, parent, _) = seen(&res);
    let parts: Vec<&str> = traceparent.split('-').collect();
    assert_eq!(parts[0], "00");
    assert_eq!(parts[1], TRACE);
    assert_ne!(parts[2], PARENT);
    assert_eq!(parts[3], "01");
    assert_eq!(parent, PARENT);
    let span = capture.only_request();
    assert_eq!(field(&span, "trace_id"), TRACE);
    assert_eq!(field(&span, "span_id"), parts[2]);
    assert_eq!(field(&span, "parent_span_id"), PARENT);

    // The caller's flags are kept, masked to the two defined bits.
    let res = app
        .handle(get(
            "/users/1",
            &[(
                "traceparent",
                "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-fe",
            )],
        ))
        .await;
    assert!(seen(&res).0.ends_with("-02"), "{:?}", seen(&res));
}

#[tokio::test(flavor = "current_thread")]
async fn a_request_without_traceparent_starts_a_sampled_trace() {
    let (capture, _guard) = capture();
    let res = app(TracingFilter::new()).handle(get("/users/1", &[])).await;
    let (traceparent, parent, state) = seen(&res);
    assert!(traceparent.starts_with("00-") && traceparent.ends_with("-01"));
    assert_eq!((parent.as_str(), state.as_str()), ("", ""));
    let span = capture.only_request();
    assert!(!span.fields.contains_key("parent_span_id"), "{span:?}");
    assert_eq!(field(&span, "trace_id"), &traceparent[3..35]);
    assert_eq!(field(&span, "span_id"), &traceparent[36..52]);
}

#[tokio::test(flavor = "current_thread")]
async fn an_invalid_traceparent_starts_a_new_trace_and_drops_tracestate() {
    let (capture, _guard) = capture();
    let upper = VALID.to_uppercase();
    let res = app(TracingFilter::new())
        .handle(get(
            "/users/1",
            &[("traceparent", &upper), ("tracestate", "congo=t61rcWkgMzE")],
        ))
        .await;
    let (traceparent, parent, state) = seen(&res);
    assert!(!traceparent.to_lowercase().contains(TRACE), "{traceparent}");
    assert!(traceparent.ends_with("-01"));
    assert_eq!((parent.as_str(), state.as_str()), ("", ""));
    assert!(!capture.only_request().fields.contains_key("parent_span_id"));
}

#[tokio::test(flavor = "current_thread")]
async fn tracestate_is_continued_with_a_valid_traceparent() {
    let (capture, _guard) = capture();
    let res = app(TracingFilter::new())
        .handle(get(
            "/users/1",
            &[("traceparent", VALID), ("tracestate", "congo=t61rcWkgMzE")],
        ))
        .await;
    assert_eq!(seen(&res).2, "congo=t61rcWkgMzE");
    assert!(
        capture.all_values().iter().all(|v| !v.contains("congo")),
        "the tracestate is never a span field"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_span_is_http_request_at_level_error_with_target_oxbloom_trace() {
    let (capture, _guard) = capture();
    app(TracingFilter::new()).handle(get("/users/1", &[])).await;
    let span = capture.only_request();
    assert_eq!(span.name, "http.request");
    assert_eq!(span.level, Level::ERROR);
    assert_eq!(span.target, "oxbloom::trace");
    assert!(span.closed, "the span closes with the request");
}

#[tokio::test(flavor = "current_thread")]
async fn span_fields_are_ids_method_uri_and_status() {
    let (capture, _guard) = capture();
    let app = app(TracingFilter::new());
    assert_eq!(app.handle(get("/users/42", &[])).await.status(), 200);
    assert_eq!(app.handle(get("/nope/9", &[])).await.status(), 404);
    let res = app.handle(Request::new(HttpMethod::Post, "/users/7")).await;
    assert_eq!(res.status(), 405);
    app.handle(get("/users/1", &[("traceparent", VALID)])).await;
    // A panic in the handler is answered 500 inside the chain, so the span gets that status.
    assert_eq!(app.handle(get("/boom", &[])).await.status(), 500);

    let spans = capture.requests();
    assert_eq!(spans.len(), 5);
    let plain = ["method", "span_id", "status", "trace_id", "uri"];
    for span in spans[..3].iter().chain(&spans[4..]) {
        assert_eq!(keys(span), plain, "{span:?}");
    }
    assert_eq!(
        keys(&spans[3]),
        [
            "method",
            "parent_span_id",
            "span_id",
            "status",
            "trace_id",
            "uri"
        ]
    );
    let summary: Vec<(&str, &str, &str)> = spans
        .iter()
        .map(|s| (field(s, "method"), field(s, "uri"), field(s, "status")))
        .collect();
    assert_eq!(
        summary,
        [
            ("GET", "/users/{id}", "200"),
            ("GET", "UNMATCHED", "404"),
            ("POST", "/users/{id}", "405"),
            ("GET", "/users/{id}", "200"),
            ("GET", "/boom", "500"),
        ]
    );
    for span in &spans {
        assert_eq!(field(span, "trace_id").len(), 32);
        assert_eq!(field(span, "span_id").len(), 16);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn unknown_method_is_other() {
    let (capture, _guard) = capture();
    app(TracingFilter::new())
        .handle(Request::new(HttpMethod::Other("BREW".into()), "/users/1"))
        .await;
    assert_eq!(field(&capture.only_request(), "method"), "OTHER");
}

#[tokio::test(flavor = "current_thread")]
async fn raw_path_query_and_header_values_never_become_fields() {
    let (capture, _guard) = capture();
    let app = app(TracingFilter::new());
    let mut req = get("/users/secret-1", &[("x-note", "secret-3")]);
    req.query = Some("token=secret-2".into());
    assert_eq!(app.handle(req).await.status(), 200);
    let mut req = get(
        "/nothing/secret-4?token=secret-5",
        &[("x-note", "secret-6")],
    );
    req.query = Some("token=secret-7".into());
    assert_eq!(app.handle(req).await.status(), 404);
    let values = capture.all_values();
    assert!(!values.is_empty());
    for value in values {
        assert!(!value.contains("secret"), "{value}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_handler_sees_the_context_through_current() {
    let (capture, _guard) = capture();
    assert!(TraceContext::current().is_none());
    let res = app(TracingFilter::new()).handle(get("/users/1", &[])).await;
    let (traceparent, _, _) = seen(&res);
    let span = capture.only_request();
    assert_eq!(
        traceparent,
        format!(
            "00-{}-{}-01",
            field(&span, "trace_id"),
            field(&span, "span_id")
        )
    );
    assert!(
        TraceContext::current().is_none(),
        "the scope ends with the chain"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn trust_incoming_false_ignores_both_headers_and_starts_a_new_trace() {
    let (capture, _guard) = capture();
    let res = app(TracingFilter::with_trust_incoming(false))
        .handle(get(
            "/users/1",
            &[("traceparent", VALID), ("tracestate", "congo=t61rcWkgMzE")],
        ))
        .await;
    let (traceparent, parent, state) = seen(&res);
    assert!(!traceparent.contains(TRACE), "{traceparent}");
    assert!(traceparent.ends_with("-01"));
    assert_eq!((parent.as_str(), state.as_str()), ("", ""));
    let span = capture.only_request();
    assert!(!span.fields.contains_key("parent_span_id"));
    assert!(capture.all_values().iter().all(|v| !v.contains(TRACE)));
}

#[tokio::test(flavor = "current_thread")]
async fn a_10_kb_traceparent_starts_a_new_trace() {
    let (capture, _guard) = capture();
    // A higher version with a long tail would be valid if it were not over 512 bytes.
    let long = format!("cc-{TRACE}-{PARENT}-01-{}", "a".repeat(10 * 1024));
    let res = app(TracingFilter::new())
        .handle(get("/users/1", &[("traceparent", &long)]))
        .await;
    let (traceparent, parent, _) = seen(&res);
    assert!(!traceparent.contains(TRACE), "{traceparent}");
    assert_eq!(parent, "");
    assert!(!capture.only_request().fields.contains_key("parent_span_id"));
}

#[tokio::test(flavor = "current_thread")]
async fn error_answers_do_not_echo_trace_headers() {
    let (_capture, _guard) = capture();
    let app = app(TracingFilter::new());
    let headers = [("traceparent", VALID), ("tracestate", "congo=t61rcWkgMzE")];
    let mut post = Request::new(HttpMethod::Post, "/users/7");
    for (name, value) in headers {
        post.headers.append(name, HeaderValue::from_static(value));
    }
    let answers = [
        app.handle(get("/nope", &headers)).await,
        app.handle(post).await,
        app.handle(get("/boom", &headers)).await,
    ];
    let statuses: Vec<StatusCode> = answers.iter().map(Response::status).collect();
    assert_eq!(statuses, [404, 405, 500]);
    for res in &answers {
        assert!(res.headers().get("traceparent").is_none());
        assert!(res.headers().get("tracestate").is_none());
        let body = String::from_utf8_lossy(res.body());
        assert!(!body.contains(TRACE) && !body.contains(PARENT), "{body}");
        assert!(!body.contains("congo"), "{body}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn metrics_tracing_and_request_log_keep_their_order() {
    let (capture, _guard) = capture();
    let registry = Arc::new(MeterRegistry::default());
    let tracing_filter = TracingFilter::new();
    let metrics = MetricsFilter::new(Arc::clone(&registry));
    let log = RequestLogFilter::new(Level::INFO, Vec::new());
    assert!(metrics.order() < tracing_filter.order() && tracing_filter.order() < log.order());
    assert_eq!(tracing_filter.order(), order::TRACING);
    let app = App::new()
        .filter(log)
        .filter(tracing_filter)
        .filter(metrics)
        .route(Route::new(HttpMethod::Get, "/users/{id}", |_| async {
            "user"
        }))
        .unwrap();
    assert_eq!(app.handle(get("/users/42", &[])).await.status(), 200);

    let request_log: Vec<EventRecord> = capture
        .events()
        .into_iter()
        .filter(|e| e.target == "oxbloom::web::request")
        .collect();
    assert_eq!(request_log.len(), 1, "{request_log:?}");
    assert_eq!(request_log[0].scope, ["http.request"]);
    let uri = [("uri".to_owned(), "/users/{id}".to_owned())];
    let view = registry
        .describe("http.server.requests", &uri)
        .expect("one request was timed");
    assert_eq!(view.measurements[0].value, 1.0);
    assert_eq!(field(&capture.only_request(), "uri"), "/users/{id}");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_dropped_request_leaves_no_context_behind() {
    let (capture, _guard) = capture();
    let app = app(TracingFilter::new());
    let cancelled = tokio::time::timeout(
        Duration::from_secs(1),
        app.handle(get("/slow", &[("traceparent", VALID)])),
    )
    .await;
    assert!(cancelled.is_err(), "the handler is still asleep");
    assert!(TraceContext::current().is_none());
    let dropped = capture.only_request();
    assert!(
        dropped.closed,
        "the span closes when the request future drops"
    );
    assert!(!dropped.fields.contains_key("status"), "{dropped:?}");

    // The next request on the same thread gets a context of its own.
    let res = app.handle(get("/users/1", &[])).await;
    let (traceparent, parent, _) = seen(&res);
    assert!(!traceparent.contains(TRACE), "{traceparent}");
    assert_eq!(parent, "");
    assert!(TraceContext::current().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_do_not_share_a_context() {
    use tracing::instrument::WithSubscriber;

    let (capture, _guard) = capture();
    let dispatch = capture.dispatch();
    let app = Arc::new(app(TracingFilter::new()));
    let mut tasks = Vec::new();
    for i in 1..=100_u64 {
        let app = Arc::clone(&app);
        let trace = format!("{i:032x}");
        let header = format!("00-{trace}-{i:016x}-01");
        let task = async move {
            let res = app.handle(get("/yield", &[("traceparent", &header)])).await;
            (trace, seen(&res))
        };
        tasks.push(tokio::spawn(task.with_subscriber(dispatch.clone())));
    }
    let mut span_ids = HashSet::new();
    for (i, task) in tasks.into_iter().enumerate() {
        let (trace, (traceparent, parent, _)) = task.await.unwrap();
        assert_eq!(&traceparent[3..35], trace, "request {i}");
        assert_eq!(parent, format!("{:016x}", i + 1));
        assert!(span_ids.insert(traceparent[36..52].to_owned()));
    }
    let spans = capture.requests();
    assert_eq!(spans.len(), 100);
    let traces: HashSet<&str> = spans.iter().map(|s| field(s, "trace_id")).collect();
    assert_eq!(traces.len(), 100);
}

#[test]
fn constructors_and_default_agree() {
    let (_capture, _guard) = capture();
    assert_eq!(TracingFilter::new().order(), order::TRACING);
    assert_eq!(TracingFilter::default().order(), order::TRACING);
    assert_eq!(
        TracingFilter::with_trust_incoming(false).order(),
        order::TRACING
    );
}
