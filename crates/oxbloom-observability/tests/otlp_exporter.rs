//! The OTLP exporter: batching, attempts, drops, shutdown and the counters. Every test runs on
//! a current-thread runtime with paused time, so no test waits in real time.

#[path = "common/otlp.rs"]
mod otlp;

use std::sync::Arc;
use std::time::Duration;

use oxbloom_config::Secret;
use oxbloom_http_client::{HttpClient, HttpClientError, InterceptedClient};
use oxbloom_observability::{
    MeterRegistry, OtlpExporter, SpanSink, TraceContext, TracePropagation,
};
use tokio::time::{Instant, sleep};

use otlp::{ScriptedClient, Step, dropped, settings, span};

const DROPPED: &str = "oxbloom.tracing.spans.dropped";

fn exporter(
    settings: &oxbloom_observability::OtlpSettings,
    client: &Arc<ScriptedClient>,
    registry: &MeterRegistry,
) -> OtlpExporter {
    let client: Arc<dyn HttpClient> = client.clone();
    OtlpExporter::new(settings, client, Some(registry)).unwrap()
}

fn finish(exporter: &OtlpExporter, n: usize) {
    for _ in 0..n {
        exporter.finish(span());
    }
}

/// The seconds from `start` to each request.
fn seconds(client: &ScriptedClient, start: Instant) -> Vec<f64> {
    client
        .requests()
        .iter()
        .map(|sent| (sent.at - start).as_secs_f64())
        .collect()
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn batches_by_size() {
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let registry = MeterRegistry::default();
    let mut s = settings(3, 100);
    s.flush_interval = Duration::from_secs(60);
    let exporter = exporter(&s, &client, &registry);
    let start = Instant::now();
    exporter.start();
    finish(&exporter, 7);
    sleep(Duration::from_secs(59)).await;
    assert_eq!(seconds(&client, start), vec![0.0, 0.0]);
    assert_eq!(client.spans().len(), 6);
    sleep(Duration::from_secs(2)).await;
    assert_eq!(seconds(&client, start), vec![0.0, 0.0, 60.0]);
    assert_eq!(client.spans().len(), 7);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn batches_by_interval_from_the_first_span() {
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let registry = MeterRegistry::default();
    let exporter = exporter(&settings(512, 2048), &client, &registry);
    let start = Instant::now();
    exporter.start();
    exporter.finish(span());
    sleep(Duration::from_secs(4)).await;
    exporter.finish(span());
    sleep(Duration::from_millis(900)).await;
    assert!(client.requests().is_empty());
    // Just past 5 s, so the worker that wakes at 5 s has run.
    sleep(Duration::from_millis(101)).await;
    assert_eq!(seconds(&client, start), vec![5.0]);
    assert_eq!(client.spans().len(), 2);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn posts_to_v1_traces_with_the_headers_and_json_content_type() {
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let registry = MeterRegistry::default();
    let mut s = settings(1, 10);
    s.headers = vec![
        (
            "authorization".to_owned(),
            Secret::new("Bearer t0k".to_owned()),
        ),
        ("x-tenant".to_owned(), Secret::new("blue".to_owned())),
    ];
    let exporter = exporter(&s, &client, &registry);
    exporter.start();
    exporter.finish(span());
    sleep(Duration::from_millis(1)).await;
    let sent = client.requests();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, "POST");
    assert_eq!(sent[0].url, "https://collector.test/otlp/v1/traces");
    let header = |name: &str| {
        sent[0]
            .headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(header("content-type").as_deref(), Some("application/json"));
    assert_eq!(header("authorization").as_deref(), Some("Bearer t0k"));
    assert_eq!(header("x-tenant").as_deref(), Some("blue"));
    let body: serde_json::Value = serde_json::from_slice(&sent[0].body).unwrap();
    assert_eq!(
        body["resourceSpans"][0]["resource"]["attributes"][0]["value"]["stringValue"],
        "oxbloom"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn success_2xx_counts_nothing() {
    for code in [200, 202, 204] {
        let client = ScriptedClient::new(vec![Step::Status(code)]);
        let registry = MeterRegistry::default();
        let exporter = exporter(&settings(2, 10), &client, &registry);
        exporter.start();
        finish(&exporter, 4);
        sleep(Duration::from_secs(10)).await;
        assert_eq!(client.requests().len(), 2, "{code}");
        for reason in ["queue_full", "export_failed", "shutdown"] {
            assert_eq!(dropped(&registry, reason), 0, "{code} {reason}");
        }
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn redirect_response_is_not_followed_or_retried() {
    let client = ScriptedClient::new(vec![Step::Status(302)]);
    let registry = MeterRegistry::default();
    let exporter = exporter(&settings(3, 10), &client, &registry);
    exporter.start();
    finish(&exporter, 3);
    sleep(Duration::from_secs(30)).await;
    let sent = client.requests();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "https://collector.test/otlp/v1/traces");
    assert_eq!(dropped(&registry, "export_failed"), 3);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn client_errors_and_most_4xx_drop_without_retry() {
    let steps = [
        Step::Status(400),
        Step::Status(413),
        Step::Error(HttpClientError::TooLarge),
        Step::Error(HttpClientError::InvalidRequest),
    ];
    for step in steps {
        let client = ScriptedClient::new(vec![step.clone()]);
        let registry = MeterRegistry::default();
        let exporter = exporter(&settings(2, 10), &client, &registry);
        exporter.start();
        finish(&exporter, 2);
        sleep(Duration::from_secs(30)).await;
        assert_eq!(client.requests().len(), 1, "{step:?}");
        assert_eq!(dropped(&registry, "export_failed"), 2, "{step:?}");
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn status_429_503_and_network_errors_retry_three_times_with_1s_and_2s() {
    let steps = [
        Step::Status(429),
        Step::Status(503),
        Step::Error(HttpClientError::Network),
        Step::Error(HttpClientError::Timeout),
    ];
    for step in steps {
        let client = ScriptedClient::new(vec![step.clone()]);
        let registry = MeterRegistry::default();
        let exporter = exporter(&settings(2, 10), &client, &registry);
        let start = Instant::now();
        exporter.start();
        finish(&exporter, 2);
        sleep(Duration::from_secs(30)).await;
        assert_eq!(seconds(&client, start), vec![0.0, 1.0, 3.0], "{step:?}");
        assert_eq!(dropped(&registry, "export_failed"), 2, "{step:?}");
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_retry_that_succeeds_counts_nothing() {
    let client = ScriptedClient::new(vec![Step::Status(503), Step::Status(200)]);
    let registry = MeterRegistry::default();
    let exporter = exporter(&settings(2, 10), &client, &registry);
    exporter.start();
    finish(&exporter, 2);
    sleep(Duration::from_secs(30)).await;
    assert_eq!(client.requests().len(), 2);
    assert_eq!(dropped(&registry, "export_failed"), 0);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_hanging_attempt_is_cut_by_the_timeout_and_retried() {
    let client = ScriptedClient::new(vec![Step::Hang]);
    let registry = MeterRegistry::default();
    let mut s = settings(1, 10);
    s.timeout = Duration::from_secs(2);
    let exporter = exporter(&s, &client, &registry);
    let start = Instant::now();
    exporter.start();
    exporter.finish(span());
    sleep(Duration::from_secs(30)).await;
    assert_eq!(seconds(&client, start), vec![0.0, 3.0, 7.0]);
    assert_eq!(dropped(&registry, "export_failed"), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn one_export_in_flight_at_a_time() {
    let client = ScriptedClient::new(vec![Step::Hang]);
    let registry = MeterRegistry::default();
    let mut s = settings(1, 10);
    s.timeout = Duration::from_secs(1);
    let exporter = exporter(&s, &client, &registry);
    exporter.start();
    finish(&exporter, 5);
    sleep(Duration::from_secs(120)).await;
    assert_eq!(client.requests().len(), 15);
    assert_eq!(client.max_in_flight(), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn full_queue_drops_and_counts_queue_full_without_blocking() {
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let registry = MeterRegistry::default();
    let exporter = exporter(&settings(4, 4), &client, &registry);
    let before = Instant::now();
    finish(&exporter, 10);
    assert_eq!(Instant::now(), before, "finish never waits");
    assert_eq!(dropped(&registry, "queue_full"), 6);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn queue_never_holds_more_than_max_queue_size() {
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let registry = MeterRegistry::default();
    let exporter = exporter(&settings(4, 4), &client, &registry);
    finish(&exporter, 10);
    exporter.start();
    sleep(Duration::from_secs(30)).await;
    assert_eq!(client.spans().len(), 4);
    assert_eq!(dropped(&registry, "queue_full"), 6);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn panicking_client_counts_export_failed_and_worker_continues() {
    let client = ScriptedClient::new(vec![Step::Panic, Step::Status(200)]);
    let registry = MeterRegistry::default();
    let exporter = exporter(&settings(2, 10), &client, &registry);
    exporter.start();
    finish(&exporter, 2);
    sleep(Duration::from_secs(1)).await;
    assert_eq!(dropped(&registry, "export_failed"), 2);
    finish(&exporter, 2);
    sleep(Duration::from_secs(1)).await;
    assert_eq!(client.requests().len(), 2);
    assert_eq!(dropped(&registry, "export_failed"), 2);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn unreachable_endpoint_cannot_stall_shutdown_beyond_timeout() {
    let client = ScriptedClient::new(vec![Step::Hang]);
    let registry = MeterRegistry::default();
    let mut s = settings(2, 10);
    s.timeout = Duration::from_secs(2);
    let exporter = exporter(&s, &client, &registry);
    exporter.start();
    finish(&exporter, 6);
    sleep(Duration::from_millis(500)).await;
    let stop = Instant::now();
    exporter.shutdown().await;
    assert!(Instant::now() - stop <= Duration::from_secs(2));
    assert_eq!(
        dropped(&registry, "export_failed") + dropped(&registry, "shutdown"),
        6
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn shutdown_sends_what_is_left_with_one_attempt_per_batch() {
    let client = ScriptedClient::new(vec![Step::Status(503)]);
    let registry = MeterRegistry::default();
    let mut s = settings(2, 10);
    s.flush_interval = Duration::from_secs(60);
    let exporter = exporter(&s, &client, &registry);
    finish(&exporter, 5);
    exporter.start();
    exporter.shutdown().await;
    assert_eq!(client.requests().len(), 3);
    assert_eq!(dropped(&registry, "export_failed"), 5);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn shutdown_cancels_a_pending_backoff() {
    let client = ScriptedClient::new(vec![Step::Status(503)]);
    let registry = MeterRegistry::default();
    let exporter = exporter(&settings(2, 10), &client, &registry);
    exporter.start();
    finish(&exporter, 2);
    sleep(Duration::from_millis(100)).await;
    assert_eq!(client.requests().len(), 1);
    let stop = Instant::now();
    exporter.shutdown().await;
    assert!(Instant::now() - stop < Duration::from_secs(1));
    assert_eq!(client.requests().len(), 2);
    assert_eq!(dropped(&registry, "export_failed"), 2);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn spans_after_shutdown_count_shutdown() {
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let registry = MeterRegistry::default();
    let exporter = exporter(&settings(2, 10), &client, &registry);
    exporter.start();
    exporter.shutdown().await;
    finish(&exporter, 3);
    sleep(Duration::from_secs(30)).await;
    assert_eq!(dropped(&registry, "shutdown"), 3);
    assert!(client.requests().is_empty());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn shutdown_before_start_drains_the_queue() {
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let registry = MeterRegistry::default();
    let exporter = exporter(&settings(2, 10), &client, &registry);
    finish(&exporter, 3);
    exporter.shutdown().await;
    assert_eq!(client.requests().len(), 2);
    assert_eq!(client.spans().len(), 3);
    finish(&exporter, 1);
    assert_eq!(dropped(&registry, "shutdown"), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn start_twice_starts_one_worker() {
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let registry = MeterRegistry::default();
    let exporter = exporter(&settings(1, 10), &client, &registry);
    exporter.start();
    exporter.start();
    finish(&exporter, 4);
    sleep(Duration::from_secs(1)).await;
    assert_eq!(client.requests().len(), 4);
    assert_eq!(client.max_in_flight(), 1);
    assert!(format!("{exporter:?}").contains("started: true"));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn spans_finished_before_start_are_exported_after_start() {
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let registry = MeterRegistry::default();
    let exporter = exporter(&settings(512, 2048), &client, &registry);
    finish(&exporter, 2);
    sleep(Duration::from_secs(10)).await;
    assert!(client.requests().is_empty());
    let start = Instant::now();
    exporter.start();
    sleep(Duration::from_secs(10)).await;
    assert_eq!(seconds(&client, start), vec![5.0]);
    assert_eq!(client.spans().len(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn counters_are_created_when_the_exporter_is_built() {
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let registry = MeterRegistry::default();
    let _exporter = exporter(&settings(2, 10), &client, &registry);
    assert_eq!(registry.series_count(DROPPED), 3);
    for reason in ["queue_full", "export_failed", "shutdown"] {
        assert_eq!(dropped(&registry, reason), 0, "{reason}");
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn without_a_registry_nothing_is_counted_and_export_works() {
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let shared: Arc<dyn HttpClient> = client.clone();
    let exporter = OtlpExporter::new(&settings(1, 2), shared, None).unwrap();
    finish(&exporter, 5);
    exporter.start();
    sleep(Duration::from_secs(1)).await;
    assert_eq!(client.spans().len(), 2);
}

#[test]
fn new_refuses_settings_without_a_valid_endpoint() {
    let client: Arc<dyn HttpClient> = ScriptedClient::new(vec![Step::Status(200)]);
    let mut s = settings(2, 10);
    s.endpoint = None;
    let error = OtlpExporter::new(&s, client.clone(), None).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("management.tracing.otlp.endpoint"),
        "{error}"
    );
    s.endpoint = Some("https://name:pa55word@collector.test/otlp".to_owned());
    let error = OtlpExporter::new(&s, client.clone(), None).unwrap_err();
    let text = format!("{error} {error:?}");
    assert!(text.contains("management.tracing.otlp.endpoint"), "{text}");
    assert!(
        !text.contains("pa55word") && !text.contains("collector.test"),
        "{text}"
    );
    let mut s = settings(20, 10);
    let error = OtlpExporter::new(&s, client.clone(), None).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("management.tracing.otlp.batch-size")
    );
    s.batch_size = 2;
    s.headers = vec![("host".to_owned(), Secret::new("h".to_owned()))];
    let error = OtlpExporter::new(&s, client, None).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("management.tracing.otlp.headers")
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn export_requests_carry_no_traceparent_even_when_finished_inside_a_request() {
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let inner: Arc<dyn HttpClient> = client.clone();
    let intercepted: Arc<dyn HttpClient> =
        Arc::new(InterceptedClient::new(inner).with(Arc::new(TracePropagation::new())));
    let exporter = OtlpExporter::new(&settings(1, 10), intercepted, None).unwrap();
    TraceContext::new_root()
        .scope(async {
            exporter.finish(span());
            exporter.start();
            sleep(Duration::from_millis(10)).await;
            exporter.finish(span());
            exporter.shutdown().await;
        })
        .await;
    // An exporter that never started drains in the task that calls `shutdown`.
    let inner: Arc<dyn HttpClient> = client.clone();
    let intercepted: Arc<dyn HttpClient> =
        Arc::new(InterceptedClient::new(inner).with(Arc::new(TracePropagation::new())));
    let unstarted = OtlpExporter::new(&settings(1, 10), intercepted, None).unwrap();
    TraceContext::new_root()
        .scope(async {
            unstarted.finish(span());
            unstarted.shutdown().await;
        })
        .await;
    let sent = client.requests();
    assert_eq!(sent.len(), 3);
    for request in sent {
        assert!(
            request
                .headers
                .iter()
                .all(|(name, _)| name != "traceparent"),
            "{:?}",
            request.headers
        );
    }
}
