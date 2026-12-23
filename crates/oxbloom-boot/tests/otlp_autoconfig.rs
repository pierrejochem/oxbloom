//! `TracingAutoConfiguration` with the feature `otlp`: the `OtlpExporter` bean, its
//! `OtlpExporterService` and the filter with the sink, run in process through `TestApp`,
//! `ContextRunner` and `OxbloomApplication`, with the default security chain so the exported
//! span has to come from a request behind authentication.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::Method;
use jsonwebtoken::{EncodingKey, Header, encode};
use oxbloom_boot::{
    AutoConfiguration, Banner, HttpClientAutoConfiguration, OtlpExporterService,
    OxbloomApplication, RunListener, Service, StartupPhase, TracingAutoConfiguration,
};
use oxbloom_config::{Config, ConfigError};
use oxbloom_di::{Container, DiError};
use oxbloom_http_client::{Body, HttpClient, HttpClientError, Request as OutRequest, Response};
use oxbloom_observability::{
    FinishedSpan, OtlpExporter, OtlpSettings, SpanSink, TraceContext, TracingFilter,
    TracingSettings,
};
use oxbloom_security::Algorithm;
use oxbloom_test::{ContextRunner, MockHttpClient, MockResponse, TestApp};
use oxbloom_web::{Controller, HttpMethod, Route};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SECRET: &str = "an-example-secret-of-32-bytes!!!";
const COLLECTOR: &str = "https://collector.test/v1/traces";
const ENABLED: &str =
    "[management.tracing.otlp]\nenabled = true\nendpoint = \"https://collector.test\"\n";

fn jwt_section() -> String {
    format!("[security.jwt]\nalgorithms = [\"HS256\"]\nsecret = \"{SECRET}\"\n")
}

fn bearer() -> String {
    let exp = jsonwebtoken::get_current_timestamp() + 300;
    let token = encode(
        &Header::new(Algorithm::HS256),
        &serde_json::json!({ "sub": "alice", "exp": exp }),
        &EncodingKey::from_secret(SECRET.as_bytes()).unwrap(),
    )
    .unwrap();
    format!("Bearer {token}")
}

/// `/trace` answers the current context as `traceparent` text, or `none`.
struct Trace;
impl Controller for Trace {
    fn routes(self: Arc<Self>) -> Vec<Route> {
        vec![Route::new(HttpMethod::Get, "/trace", |_| async {
            TraceContext::current().map_or_else(|| "none".to_owned(), |c| c.traceparent())
        })]
    }
}

fn trace_controller(b: oxbloom_di::ContainerBuilder) -> oxbloom_di::ContainerBuilder {
    b.instance(Trace)
        .provides(|c: Arc<Trace>| -> Arc<dyn Controller> { c })
}

/// A mock collector that answers 200 to the export URL.
fn collector() -> Arc<MockHttpClient> {
    let mock = Arc::new(MockHttpClient::new());
    mock.on(Method::POST, COLLECTOR, MockResponse::status(200));
    mock
}

/// Registers `mock` as the `dyn HttpClient` bean.
fn with_client(
    mock: Arc<MockHttpClient>,
) -> impl FnOnce(oxbloom_di::ContainerBuilder) -> oxbloom_di::ContainerBuilder + Send + 'static {
    move |b| {
        b.instance(mock)
            .provides(|c: Arc<Arc<MockHttpClient>>| -> Arc<dyn HttpClient> { (*c).clone() })
    }
}

/// The secured slice with the tracing group, the controller, the JWT section and `extra`.
fn secured(extra: &str) -> TestApp {
    TestApp::secured()
        .auto_configuration::<TracingAutoConfiguration>()
        .configure(trace_controller)
        .config_str(format!("{}{extra}", jwt_section()))
}

fn runner(toml: &str, mock: Arc<MockHttpClient>) -> ContextRunner {
    ContextRunner::new()
        .auto_configuration::<TracingAutoConfiguration>()
        .configure(with_client(mock))
        .config_str(toml.to_owned())
}

/// Sends one authenticated request to `/trace` and returns the context the handler saw.
async fn traced_request(app: &oxbloom_test::RunningApp) -> TraceContext {
    let res = app
        .client()
        .get("/trace")
        .header("authorization", bearer().as_str())
        .send()
        .await;
    assert_eq!(res.status(), 200);
    TraceContext::parse_traceparent(&res.text()).unwrap()
}

/// The parsed JSON body of an export request.
fn body_json(request: &OutRequest) -> Value {
    match request.body_ref() {
        Body::Bytes(bytes) => serde_json::from_slice(bytes).unwrap(),
        other => panic!("not a byte body: {other:?}"),
    }
}

/// Every span of every export body.
fn spans(bodies: &[Value]) -> Vec<Value> {
    bodies
        .iter()
        .flat_map(|b| b["resourceSpans"].as_array().unwrap().clone())
        .flat_map(|r| r["scopeSpans"].as_array().unwrap().clone())
        .flat_map(|s| s["spans"].as_array().unwrap().clone())
        .collect()
}

fn attribute<'a>(span: &'a Value, key: &str) -> Option<&'a Value> {
    span["attributes"]
        .as_array()?
        .iter()
        .find(|a| a["key"] == key)
        .map(|a| &a["value"])
}

#[tokio::test]
async fn exporter_and_service_exist_only_when_enabled() {
    for toml in [
        "",
        "[management.tracing.otlp]\nenabled = false\nendpoint = \"https://collector.test\"\n",
    ] {
        runner(toml, collector())
            .run(|view| {
                assert!(view.contains::<TracingFilter>());
                assert!(!view.contains::<OtlpExporter>());
                assert!(!view.contains::<OtlpExporterService>());
            })
            .await;
    }
    // A header value from the configuration is a secret: no bean's `Debug` shows it, nor the
    // endpoint.
    let toml = format!(
        "{ENABLED}[management.tracing.otlp.headers]\nauthorization = \"Bearer s3cr3t-token\"\n"
    );
    runner(&toml, collector())
        .run(|view| {
            let beans = [
                format!("{:?}", view.get::<OtlpExporter>().unwrap()),
                format!("{:?}", view.get::<OtlpExporterService>().unwrap()),
                format!("{:?}", view.get::<TracingSettings>().unwrap()),
                format!("{:?}", view.get::<TracingFilter>().unwrap()),
            ];
            for text in beans {
                assert!(!text.contains("s3cr3t"), "{text}");
                assert!(!text.contains("collector.test"), "{text}");
            }
        })
        .await;
}

#[tokio::test]
async fn filter_has_a_sink_only_when_enabled() {
    for (toml, sink) in [
        ("", false),
        ("[management.tracing.otlp]\nenabled = false\n", false),
        (ENABLED, true),
    ] {
        runner(toml, collector())
            .run(move |view| {
                let filter = format!("{:?}", view.get::<TracingFilter>().unwrap());
                assert!(
                    filter.contains(&format!("sink: {sink}")),
                    "{toml}: {filter}"
                );
            })
            .await;
    }
}

#[tokio::test]
async fn a_sampled_request_behind_the_security_chain_is_exported_with_the_handler_context() {
    let mock = collector();
    let app = secured(ENABLED)
        .configure(with_client(mock.clone()))
        .start()
        .await;
    let seen = traced_request(&app).await;
    app.stop().await;

    let requests = mock.requests();
    assert_eq!(requests.len(), 1, "{:?}", mock.unmatched_requests());
    assert_eq!(requests[0].method(), Method::POST);
    assert_eq!(requests[0].url(), COLLECTOR);
    let spans = spans(&[body_json(&requests[0])]);
    assert_eq!(spans.len(), 1);
    let span = &spans[0];
    assert_eq!(span["traceId"], seen.trace_id.to_string().as_str());
    assert_eq!(span["spanId"], seen.span_id.to_string().as_str());
    assert_eq!(
        attribute(span, "http.route"),
        Some(&serde_json::json!({"stringValue": "/trace"}))
    );
    assert_eq!(
        attribute(span, "http.response.status_code"),
        Some(&serde_json::json!({"intValue": "200"}))
    );
}

#[tokio::test]
async fn a_run_that_stops_flushes_the_last_spans() {
    let mock = collector();
    let app = secured(&format!("{ENABLED}flush-interval = \"60s\"\n"))
        .configure(with_client(mock.clone()))
        .start()
        .await;
    let seen = traced_request(&app).await;
    // Nothing is sent before the stop: the batch is not full and the interval is long.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(mock.request_count(), 0);
    app.stop().await;

    let bodies: Vec<Value> = mock.requests().iter().map(body_json).collect();
    let spans = spans(&bodies);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0]["traceId"], seen.trace_id.to_string().as_str());
}

#[tokio::test]
async fn enabled_without_an_http_client_bean_fails_naming_the_key() {
    let error = secured(ENABLED)
        .exclude::<HttpClientAutoConfiguration>()
        .start_failing()
        .await;
    assert_eq!(error.phase(), StartupPhase::Container);
    let di = error.find_cause::<DiError>().expect("a DiError cause");
    assert!(matches!(di, DiError::Creation { .. }), "{di:?}");
    let text = error
        .find_cause::<ConfigError>()
        .expect("a ConfigError cause")
        .to_string();
    assert!(text.contains("management.tracing.otlp.enabled"), "{text}");
    assert!(text.contains("dyn HttpClient"), "{text}");
    assert!(!text.contains("collector.test"), "{text}");
}

#[tokio::test]
async fn otlp_refuses_a_client_that_follows_redirects() {
    let error = secured(&format!("{ENABLED}[http.client]\nfollow-redirects = 1\n"))
        .auto_configuration::<HttpClientAutoConfiguration>()
        .start_failing()
        .await;
    assert_eq!(error.phase(), StartupPhase::Container);
    let di = error.find_cause::<DiError>().expect("a DiError cause");
    assert!(matches!(di, DiError::Creation { .. }), "{di:?}");
    let text = error
        .find_cause::<ConfigError>()
        .expect("a ConfigError cause")
        .to_string();
    assert!(text.contains("management.tracing.otlp.enabled"), "{text}");
    assert!(text.contains("http.client.follow-redirects"), "{text}");
    assert!(!text.contains("collector.test"), "{text}");

    // An application client does not change the check: the key still refuses the start.
    let error = secured(&format!("{ENABLED}[http.client]\nfollow-redirects = 3\n"))
        .configure(with_client(collector()))
        .start_failing()
        .await;
    let text = error.find_cause::<ConfigError>().unwrap().to_string();
    assert!(text.contains("http.client.follow-redirects"), "{text}");

    // `0` builds.
    let app = secured(&format!("{ENABLED}[http.client]\nfollow-redirects = 0\n"))
        .auto_configuration::<HttpClientAutoConfiguration>()
        .start()
        .await;
    app.stop().await;
}

#[tokio::test]
async fn tracing_disabled_with_otlp_enabled_registers_nothing_and_is_silent() {
    let mock = collector();
    runner(
        &format!("[management.tracing]\nenabled = false\n{ENABLED}"),
        mock.clone(),
    )
    .run(|view| {
        assert!(!view.contains::<TracingSettings>());
        assert!(!view.contains::<TracingFilter>());
        assert!(!view.contains::<OtlpExporter>());
        assert!(!view.contains::<OtlpExporterService>());
        let output = view.output().contents();
        assert!(!output.contains("otlp"), "{output}");
    })
    .await;
    assert_eq!(mock.request_count(), 0);
}

#[tokio::test]
async fn otlp_keys_fail_the_build_with_the_config_error() {
    for (toml, key) in [
        ("[management.tracing.otlp]\nunknown = 1\n", "`unknown`"),
        (
            "[management.tracing.otlp]\nbatch-size = \"many\"\n",
            "management.tracing.otlp.batch-size",
        ),
    ] {
        let error = secured(toml)
            .configure(with_client(collector()))
            .start_failing()
            .await;
        assert_eq!(error.phase(), StartupPhase::Container, "{toml}");
        let text = error
            .find_cause::<ConfigError>()
            .expect("a ConfigError cause")
            .to_string();
        assert!(text.contains(key), "{key}: {text}");
        assert!(!text.contains("many"), "{text}");
    }
}

#[test]
fn property_metadata_lists_the_otlp_keys() {
    let metadata = TracingAutoConfiguration::properties();
    let expected: Vec<_> = TracingSettings::PROPERTIES
        .iter()
        .chain(OtlpSettings::PROPERTIES)
        .collect();
    assert_eq!(metadata.len(), 10);
    assert_eq!(expected.len(), 10);
    for ((key, kind, default, description), p) in expected.into_iter().zip(metadata) {
        assert_eq!(p.key, *key);
        assert_eq!(p.type_name, *kind);
        let default = (!default.is_empty()).then_some(*default);
        assert_eq!(p.default, default, "{key}");
        assert_eq!(p.description, *description);
    }
    let keys: Vec<_> = metadata.iter().map(|p| p.key).collect();
    assert_eq!(
        keys,
        [
            "management.tracing.enabled",
            "management.tracing.trust-incoming",
            "management.tracing.otlp.enabled",
            "management.tracing.otlp.endpoint",
            "management.tracing.otlp.headers",
            "management.tracing.otlp.timeout",
            "management.tracing.otlp.batch-size",
            "management.tracing.otlp.max-queue-size",
            "management.tracing.otlp.flush-interval",
            "management.tracing.otlp.service-name",
        ]
    );
    let listed = OxbloomApplication::builder()
        .auto_configuration::<TracingAutoConfiguration>()
        .property_metadata()
        .iter()
        .filter(|p| p.key.starts_with("management.tracing."))
        .count();
    assert_eq!(listed, 10);
}

/// A client whose calls never answer; it counts the calls.
struct Hanging(Arc<std::sync::atomic::AtomicUsize>);

#[async_trait::async_trait]
impl HttpClient for Hanging {
    async fn execute(&self, _: OutRequest) -> Result<Response, HttpClientError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::future::pending().await
    }
}

/// Finishes `count` spans on the exporter bean when the context is ready.
#[derive(Clone)]
struct FinishSpans(usize);
impl RunListener for FinishSpans {
    fn context_ready(&self, c: &Container) {
        let exporter = c.get::<OtlpExporter>().unwrap();
        let context = TraceContext::new_root();
        for _ in 0..self.0 {
            exporter.finish(FinishedSpan::new(&context, 1, 2, None, Some(200), "GET"));
        }
    }
}

#[tokio::test]
async fn boot_stop_deadline_bounds_the_flush() {
    let toml = "[management.tracing.otlp]\nenabled = true\nendpoint = \"https://collector.test\"\n\
                timeout = \"10s\"\n";
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hanging = Hanging(calls.clone());
    let builder = OxbloomApplication::builder()
        .with_config(Config::from_str(toml).unwrap())
        .banner(Banner::off())
        .output(std::io::sink())
        .shutdown_timeout(Duration::from_millis(300))
        .listener(FinishSpans(3))
        .auto_configuration::<TracingAutoConfiguration>()
        .configure(|b| {
            b.instance(hanging)
                .provides(|c: Arc<Hanging>| -> Arc<dyn HttpClient> { c })
        });
    builder.shutdown_handle().trigger();
    let started = std::time::Instant::now();
    let run = tokio::time::timeout(Duration::from_secs(5), builder.run()).await;
    assert!(run.is_ok(), "the run did not end within 5 seconds");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    // The exporter really sent a batch into the hanging client, so its 10 s flush is what the
    // 300 ms deadline of boot cut.
    assert!(calls.load(std::sync::atomic::Ordering::SeqCst) >= 1);
}

/// One request a local collector read: the request line, the headers in lowercase and the
/// body.
type Read = (String, String, Vec<u8>);

/// What a local collector read, in order.
#[derive(Clone, Default)]
struct Received(Arc<Mutex<Vec<Read>>>);

/// Starts a collector on `127.0.0.1:0` that answers every request with `answer` and closes the
/// connection; returns its base URL.
async fn local_collector(answer: &'static str, received: Received) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let received = received.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                let head_end = loop {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                    if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
                let length = head
                    .lines()
                    .find_map(|l| {
                        let (name, value) = l.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
                while buffer.len() < head_end + length {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                }
                let (line, headers) = head.split_once("\r\n").unwrap_or((&head, ""));
                received.0.lock().unwrap().push((
                    line.to_owned(),
                    headers.to_ascii_lowercase(),
                    buffer[head_end..].to_vec(),
                ));
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

fn local_app(endpoint: &str) -> TestApp {
    secured(&format!(
        "[management.tracing.otlp]\nenabled = true\nendpoint = \"{endpoint}\"\n"
    ))
    .auto_configuration::<HttpClientAutoConfiguration>()
}

#[tokio::test]
async fn exports_the_request_span_to_a_local_collector_and_flushes_on_stop() {
    let received = Received::default();
    let endpoint = local_collector(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\
         connection: close\r\n\r\n{}",
        received.clone(),
    )
    .await;
    let app = local_app(&endpoint).start().await;
    let seen = traced_request(&app).await;
    app.stop().await;

    let received = received.0.lock().unwrap().clone();
    assert_eq!(received.len(), 1, "{received:?}");
    let (line, headers, body) = &received[0];
    assert!(line.starts_with("POST /v1/traces "), "{line}");
    assert!(
        headers.contains("content-type: application/json"),
        "{headers}"
    );
    let body: Value = serde_json::from_slice(body).unwrap();
    let spans = spans(&[body]);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0]["traceId"], seen.trace_id.to_string().as_str());
}

#[tokio::test]
async fn a_302_from_the_collector_is_not_followed() {
    let received = Received::default();
    let endpoint = local_collector(
        "HTTP/1.1 302 Found\r\nlocation: /elsewhere\r\ncontent-length: 0\r\n\
         connection: close\r\n\r\n",
        received.clone(),
    )
    .await;
    let app = local_app(&endpoint).start().await;
    traced_request(&app).await;
    app.stop().await;
    // Give a followed redirect, if any, the time to arrive.
    tokio::time::sleep(Duration::from_millis(100)).await;

    let received = received.0.lock().unwrap().clone();
    assert_eq!(received.len(), 1, "{received:?}");
    assert!(
        received[0].0.starts_with("POST /v1/traces "),
        "{:?}",
        received[0].0
    );
    assert!(
        received
            .iter()
            .all(|(line, _, _)| !line.contains("/elsewhere"))
    );
}

#[test]
fn the_service_starts_before_the_web_server_and_does_not_keep_the_run_alive() {
    let mut settings = OtlpSettings::default();
    settings.endpoint = Some("https://collector.test".to_owned());
    let exporter = OtlpExporter::new(&settings, collector(), None).unwrap();
    let service = OtlpExporterService::new(Arc::new(exporter));
    assert_eq!(service.phase(), 0);
    assert!(!service.keeps_running());
}
