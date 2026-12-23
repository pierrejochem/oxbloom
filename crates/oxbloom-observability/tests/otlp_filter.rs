//! The tracing filter with the OTLP exporter as its sink: what reaches the collector, and that
//! an unhealthy collector never changes an answer or delays a request.

#[path = "common/otlp.rs"]
mod otlp;

use std::sync::Arc;
use std::time::{Duration, Instant};

use http::HeaderValue;
use oxbloom_http_client::{HttpClient, HttpClientError};
use oxbloom_observability::{OtlpExporter, SpanSink, TraceContext, TracingFilter};
use oxbloom_web::{App, HttpMethod, Request, Route};

use otlp::{ScriptedClient, Step, settings};

const SAMPLED: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

fn build(filter: TracingFilter) -> App {
    App::new()
        .filter(filter)
        .route(Route::new(HttpMethod::Get, "/users/{id}", |_| async {
            TraceContext::current()
                .map(|c| c.traceparent())
                .unwrap_or_default()
        }))
        .unwrap()
}

fn exporter(client: &Arc<ScriptedClient>, batch_size: usize) -> Arc<OtlpExporter> {
    let client: Arc<dyn HttpClient> = client.clone();
    Arc::new(OtlpExporter::new(&settings(batch_size, 2048), client, None).unwrap())
}

fn filter(exporter: &Arc<OtlpExporter>, trust: bool) -> TracingFilter {
    let sink: Arc<dyn SpanSink> = exporter.clone();
    TracingFilter::with_trust_incoming(trust).with_sink(sink)
}

fn hostile() -> Request {
    let mut req = Request::new(HttpMethod::Other("BREW-secret-1".into()), "/users/secret-2");
    req.query = Some("token=secret-3".into());
    req.headers
        .append("x-note", HeaderValue::from_static("secret-4"));
    req.headers
        .append("traceparent", HeaderValue::from_static(SAMPLED));
    req.headers
        .append("tracestate", HeaderValue::from_static("k=secret-5"));
    req
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn hostile_path_query_headers_and_method_never_reach_the_body() {
    // Without trust nothing of the caller is sent.
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let exporter = exporter(&client, 512);
    exporter.start();
    let app = build(filter(&exporter, false));
    app.handle(hostile()).await;
    exporter.shutdown().await;
    let body = String::from_utf8(client.requests()[0].body.clone()).unwrap();
    assert!(!body.contains("secret"), "{body}");
    assert!(!body.contains("traceState"), "{body}");
    assert!(body.contains("_OTHER"), "{body}");
    assert!(body.contains("/users/{id}"), "{body}");
    assert!(body.contains("405"), "{body}");

    // With trust the only caller text is the validated tracestate.
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let exporter = exporter_for(&client);
    exporter.start();
    let app = build(filter(&exporter, true));
    app.handle(hostile()).await;
    exporter.shutdown().await;
    let body = String::from_utf8(client.requests()[0].body.clone()).unwrap();
    assert_eq!(body.matches("secret").count(), 1, "{body}");
    assert!(body.contains("k=secret-5"), "{body}");
    assert!(!body.contains("secret-1"), "{body}");
}

fn exporter_for(client: &Arc<ScriptedClient>) -> Arc<OtlpExporter> {
    exporter(client, 512)
}

async fn answers(app: &App, n: usize) -> Vec<(u16, Vec<u8>, usize)> {
    let mut out = Vec::new();
    for _ in 0..n {
        let mut req = Request::new(HttpMethod::Get, "/users/1");
        req.headers
            .append("traceparent", HeaderValue::from_static(SAMPLED));
        let res = app.handle(req).await;
        // The span ids differ per request, so compare the status, the header count and the
        // body with the span id cut off.
        let body = res.body().to_vec();
        out.push((
            res.status().as_u16(),
            body[..36].to_vec(),
            res.headers().len(),
        ));
    }
    out
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn down_endpoint_does_not_change_responses() {
    let client = ScriptedClient::new(vec![Step::Error(HttpClientError::Network)]);
    let exporter = exporter(&client, 1);
    exporter.start();
    let with = build(filter(&exporter, true));
    let without = build(TracingFilter::new());
    let a = answers(&with, 20).await;
    let b = answers(&without, 20).await;
    assert_eq!(a, b);
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(!client.requests().is_empty(), "the exporter did try");
}

#[tokio::test(flavor = "current_thread")]
async fn hanging_endpoint_does_not_delay_requests() {
    let client = ScriptedClient::new(vec![Step::Hang]);
    let exporter = exporter(&client, 1);
    exporter.start();
    let app = build(filter(&exporter, true));
    for _ in 0..50 {
        let started = Instant::now();
        let mut req = Request::new(HttpMethod::Get, "/users/1");
        req.headers
            .append("traceparent", HeaderValue::from_static(SAMPLED));
        let res = app.handle(req).await;
        assert_eq!(res.status().as_u16(), 200);
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "{:?}",
            started.elapsed()
        );
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn exported_span_ids_equal_the_handler_context() {
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let exporter = exporter(&client, 512);
    exporter.start();
    let app = build(filter(&exporter, true));
    let mut req = Request::new(HttpMethod::Get, "/users/1");
    req.headers
        .append("traceparent", HeaderValue::from_static(SAMPLED));
    let res = app.handle(req).await;
    let seen = String::from_utf8(res.body().to_vec()).unwrap();
    exporter.shutdown().await;
    let spans = client.spans();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0]["traceId"], seen[3..35]);
    assert_eq!(spans[0]["spanId"], seen[36..52]);
    assert_eq!(spans[0]["parentSpanId"], "00f067aa0ba902b7");
}
