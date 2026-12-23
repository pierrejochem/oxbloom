//! `TracePropagation`: which headers an outgoing call carries inside and outside a request.
//! The event it logs is checked in its own test binary, `trace_propagation_event.rs`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::{HeaderMap, HeaderValue, StatusCode};
use oxbloom_http_client::{
    HttpClient, HttpClientError, InterceptedClient, Interceptor, Request, Response, RetryingClient,
};
use oxbloom_observability::{TraceContext, TracePropagation, TracingFilter};
use oxbloom_tasks::{Jitter, RetryPolicy};
use oxbloom_web::{App, HttpMethod, Route};

const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const VALID: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-03";
const URL: &str = "https://api.example.test/things";

/// An inner client that records the headers of each attempt and plays back statuses.
#[derive(Default)]
struct Recorder {
    seen: Mutex<Vec<HeaderMap>>,
    statuses: Mutex<VecDeque<u16>>,
}

impl Recorder {
    fn with_statuses(statuses: &[u16]) -> Arc<Recorder> {
        let recorder = Recorder::default();
        recorder.statuses.lock().unwrap().extend(statuses);
        Arc::new(recorder)
    }

    fn seen(&self) -> Vec<HeaderMap> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl HttpClient for Recorder {
    async fn execute(&self, request: Request) -> Result<Response, HttpClientError> {
        self.seen.lock().unwrap().push(request.headers().clone());
        let status = self.statuses.lock().unwrap().pop_front().unwrap_or(200);
        Ok(Response::new(
            StatusCode::from_u16(status).unwrap(),
            HeaderMap::new(),
            Vec::new(),
        ))
    }
}

fn client(recorder: &Arc<Recorder>) -> InterceptedClient {
    InterceptedClient::new(recorder.clone()).with(Arc::new(TracePropagation::new()))
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).map(|v| v.to_str().unwrap().to_owned())
}

/// `(trace id, span id, flags)` of a `traceparent` value.
fn parts(value: &str) -> (String, String, String) {
    let fields: Vec<&str> = value.split('-').collect();
    assert_eq!(fields.len(), 4, "{value}");
    assert_eq!(fields[0], "00");
    (
        fields[1].to_owned(),
        fields[2].to_owned(),
        fields[3].to_owned(),
    )
}

/// An app whose handler calls out through `client`, with the caller's own headers set.
fn app(
    client: Arc<InterceptedClient>,
    caller_headers: &'static [(&'static str, &'static str)],
) -> App {
    App::new()
        .filter(TracingFilter::new())
        .route(Route::new(HttpMethod::Get, "/call", move |_| {
            let client = client.clone();
            async move {
                let mut request = Request::get(URL);
                for (name, value) in caller_headers {
                    request = request.header(name, value);
                }
                client.execute(request).await.unwrap();
                TraceContext::current()
                    .expect("inside a request")
                    .traceparent()
            }
        }))
        .unwrap()
}

fn get(headers: &[(&'static str, &str)]) -> oxbloom_web::Request {
    let mut req = oxbloom_web::Request::new(HttpMethod::Get, "/call");
    for (name, value) in headers {
        req.headers
            .append(*name, HeaderValue::from_str(value).unwrap());
    }
    req
}

fn body(res: &oxbloom_web::Response) -> String {
    String::from_utf8(res.body().to_vec()).unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn inside_a_request_the_header_has_the_request_trace_id_and_a_new_span_id() {
    let recorder = Recorder::with_statuses(&[]);
    let app = app(Arc::new(client(&recorder)), &[]);
    let res = app.handle(get(&[("traceparent", VALID)])).await;
    let (trace, request_span, _) = parts(&body(&res));
    let seen = recorder.seen();
    assert_eq!(seen.len(), 1);
    let (sent_trace, sent_span, flags) = parts(&header(&seen[0], "traceparent").unwrap());
    assert_eq!(sent_trace, TRACE);
    assert_eq!(sent_trace, trace);
    assert_eq!(flags, "03", "the caller's flags are kept");
    assert_ne!(sent_span, request_span);
    assert_ne!(sent_span, "0".repeat(16));
}

#[tokio::test(flavor = "current_thread")]
async fn tracestate_is_forwarded_only_from_the_context() {
    let recorder = Recorder::with_statuses(&[]);
    let app = app(Arc::new(client(&recorder)), &[]);
    app.handle(get(&[("traceparent", VALID), ("tracestate", "vendor=one")]))
        .await;
    // A tracestate without a valid traceparent is dropped by the filter, so it is not forwarded.
    app.handle(get(&[("tracestate", "vendor=two")])).await;
    app.handle(get(&[("traceparent", VALID)])).await;
    let seen = recorder.seen();
    assert_eq!(seen.len(), 3);
    assert_eq!(
        header(&seen[0], "tracestate").as_deref(),
        Some("vendor=one")
    );
    assert_eq!(header(&seen[1], "tracestate"), None);
    assert_eq!(header(&seen[2], "tracestate"), None);
    for headers in &seen {
        assert_eq!(headers.get_all("traceparent").iter().count(), 1);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_caller_set_traceparent_and_tracestate_are_replaced_or_removed() {
    let caller: &'static [(&str, &str)] = &[
        (
            "TraceParent",
            "00-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-bbbbbbbbbbbbbbbb-01",
        ),
        ("TRACESTATE", "caller=secret"),
        ("x-other", "kept"),
    ];
    let recorder = Recorder::with_statuses(&[]);
    let app = app(Arc::new(client(&recorder)), caller);
    // The request has no tracestate: the caller's one is removed.
    app.handle(get(&[("traceparent", VALID)])).await;
    // The request has one: the context's value replaces the caller's one.
    app.handle(get(&[("traceparent", VALID), ("tracestate", "vendor=one")]))
        .await;
    let seen = recorder.seen();
    assert_eq!(seen.len(), 2);
    for headers in &seen {
        let values: Vec<_> = headers.get_all("traceparent").iter().collect();
        assert_eq!(values.len(), 1);
        let (trace, _, _) = parts(values[0].to_str().unwrap());
        assert_eq!(trace, TRACE, "the caller's traceparent is replaced");
        assert_eq!(header(headers, "x-other").as_deref(), Some("kept"));
    }
    assert_eq!(header(&seen[0], "tracestate"), None);
    assert_eq!(
        header(&seen[1], "tracestate").as_deref(),
        Some("vendor=one")
    );
}

#[tokio::test]
async fn outside_a_request_nothing_is_added_and_the_request_is_unchanged() {
    assert!(TraceContext::current().is_none());
    let interceptor = TracePropagation::new();

    let mut request = Request::get(URL);
    let before = request.headers().clone();
    interceptor.before(&mut request).await.unwrap();
    assert_eq!(*request.headers(), before);
    assert!(request.headers().is_empty());

    let mut request = Request::get(URL)
        .header(
            "traceparent",
            "00-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-bbbbbbbbbbbbbbbb-01",
        )
        .header("tracestate", "caller=value");
    let before = request.headers().clone();
    interceptor.before(&mut request).await.unwrap();
    assert_eq!(
        *request.headers(),
        before,
        "the caller's headers are not touched"
    );

    let recorder = Recorder::with_statuses(&[]);
    client(&recorder).execute(Request::get(URL)).await.unwrap();
    assert!(recorder.seen()[0].is_empty());
}

#[tokio::test]
async fn each_call_gets_its_own_span_id_and_a_retry_reuses_it() {
    let recorder = Recorder::with_statuses(&[503, 200, 200]);
    let policy = RetryPolicy {
        max_attempts: 3,
        initial: Duration::from_millis(1),
        jitter: Jitter::None,
        ..RetryPolicy::default()
    };
    let retrying = Arc::new(RetryingClient::new(recorder.clone(), policy));
    let client = InterceptedClient::new(retrying).with(Arc::new(TracePropagation::new()));

    let root = TraceContext::new_root();
    root.clone()
        .scope(async {
            client.execute(Request::get(URL)).await.unwrap();
            client.execute(Request::get(URL)).await.unwrap();
        })
        .await;

    let seen = recorder.seen();
    assert_eq!(seen.len(), 3, "one call with a retry, then a second call");
    let span = |headers: &HeaderMap| parts(&header(headers, "traceparent").unwrap()).1;
    assert_eq!(
        span(&seen[0]),
        span(&seen[1]),
        "the retry reuses the span id"
    );
    assert_ne!(
        span(&seen[1]),
        span(&seen[2]),
        "the second call has a new one"
    );
    for headers in &seen {
        let (trace, span, _) = parts(&header(headers, "traceparent").unwrap());
        assert_eq!(trace, root.trace_id.to_string());
        assert_ne!(span, root.span_id.to_string());
    }
}

#[tokio::test]
async fn a_spawned_task_carries_no_header_unless_scope_is_used() {
    let recorder = Recorder::with_statuses(&[]);
    let client = Arc::new(client(&recorder));
    let root = TraceContext::new_root();
    root.clone()
        .scope(async {
            let plain = client.clone();
            tokio::spawn(async move { plain.execute(Request::get(URL)).await.unwrap() })
                .await
                .unwrap();
            let scoped = client.clone();
            let ctx = TraceContext::current().unwrap();
            tokio::spawn(
                ctx.scope(async move { scoped.execute(Request::get(URL)).await.unwrap() }),
            )
            .await
            .unwrap();
        })
        .await;
    let seen = recorder.seen();
    assert_eq!(seen.len(), 2);
    assert!(
        seen[0].is_empty(),
        "a plain spawn does not inherit the context"
    );
    let (trace, _, _) = parts(&header(&seen[1], "traceparent").unwrap());
    assert_eq!(trace, root.trace_id.to_string());
}
