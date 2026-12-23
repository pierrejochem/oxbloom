//! The log events of the OTLP exporter. This file is its own test binary, and every test
//! installs its subscriber with `set_default` before the first event, because a thread
//! without a subscriber can cache a callsite as off and hide later events.

#[path = "common/otlp.rs"]
mod otlp;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use oxbloom_config::{Config, Secret};
use oxbloom_http_client::HttpClient;
use oxbloom_observability::{MeterRegistry, OtlpExporter, OtlpSettings, SpanSink, Tags};
use tokio::time::sleep;
use tracing::field::{Field, Visit};
use tracing::subscriber::DefaultGuard;
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

use otlp::{ScriptedClient, Step, settings, span};

const TARGET: &str = "oxbloom::trace::otlp";

/// One captured event: level, target and the fields as `(name, value)` text.
#[derive(Clone, Debug)]
struct Captured {
    level: tracing::Level,
    target: String,
    fields: Vec<(String, String)>,
}

impl Captured {
    fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn text(&self) -> String {
        format!("{self:?}")
    }
}

#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<Captured>>>);

impl Events {
    fn install() -> (Events, DefaultGuard) {
        let events = Events::default();
        let guard =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
        (events, guard)
    }

    fn all(&self) -> Vec<Captured> {
        self.0.lock().unwrap().clone()
    }

    /// The events of the exporter's target.
    fn exporter(&self) -> Vec<Captured> {
        self.all()
            .into_iter()
            .filter(|event| event.target == TARGET)
            .collect()
    }
}

impl<S: Subscriber> Layer<S> for Events {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut fields = Fields(Vec::new());
        event.record(&mut fields);
        self.0.lock().unwrap().push(Captured {
            level: *event.metadata().level(),
            target: event.metadata().target().to_owned(),
            fields: fields.0,
        });
    }
}

struct Fields(Vec<(String, String)>);

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push((field.name().to_owned(), value.to_owned()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name().to_owned(), format!("{value:?}")));
    }
}

fn exporter(
    settings: &OtlpSettings,
    client: &Arc<ScriptedClient>,
    registry: Option<&MeterRegistry>,
) -> OtlpExporter {
    let client: Arc<dyn HttpClient> = client.clone();
    OtlpExporter::new(settings, client, registry).unwrap()
}

fn finish(exporter: &OtlpExporter, n: usize) {
    for _ in 0..n {
        exporter.finish(span());
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn failures_warn_at_most_once_per_minute_with_the_cause_and_the_count() {
    let (events, _guard) = Events::install();
    let client = ScriptedClient::new(vec![Step::Status(503)]);
    let exporter = exporter(&settings(2, 10), &client, None);
    exporter.start();
    // The first batch fails after its third attempt at 3 s, the second at 8 s.
    finish(&exporter, 2);
    sleep(Duration::from_secs(5)).await;
    finish(&exporter, 2);
    sleep(Duration::from_secs(5)).await;
    let warned = events.exporter();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert_eq!(warned[0].level, tracing::Level::WARN);
    assert_eq!(warned[0].field("cause"), Some("status 503"));
    assert_eq!(warned[0].field("dropped"), Some("2"));
    assert_eq!(warned[0].field("message"), Some("OTLP spans were dropped"));
    // The third batch fails at 64 s, more than 60 s after the first warning.
    sleep(Duration::from_secs(51)).await;
    finish(&exporter, 2);
    sleep(Duration::from_secs(9)).await;
    let warned = events.exporter();
    assert_eq!(warned.len(), 2, "{warned:?}");
    assert_eq!(warned[1].field("cause"), Some("status 503"));
    assert_eq!(warned[1].field("dropped"), Some("4"));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn queue_full_is_warned_from_the_worker() {
    let (events, _guard) = Events::install();
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let registry = MeterRegistry::default();
    let exporter = exporter(&settings(2, 2), &client, Some(&registry));
    finish(&exporter, 5);
    assert!(events.exporter().is_empty(), "finish never logs");
    exporter.start();
    sleep(Duration::from_secs(1)).await;
    let warned = events.exporter();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert_eq!(warned[0].field("cause"), Some("queue full"));
    assert_eq!(warned[0].field("dropped"), Some("3"));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn export_failure_warning_has_no_url_and_no_header() {
    let (events, _guard) = Events::install();
    let client = ScriptedClient::new(vec![Step::Status(401)]);
    let mut s = settings(1, 10);
    s.endpoint = Some("https://user-free.collector.test/p".to_owned());
    s.headers = vec![("x-api-key".to_owned(), Secret::new("hdr-secret".to_owned()))];
    let exporter = exporter(&s, &client, None);
    exporter.start();
    exporter.finish(span());
    sleep(Duration::from_secs(1)).await;
    exporter.shutdown().await;
    let all = events.all();
    assert!(!events.exporter().is_empty());
    for event in all {
        let text = event.text();
        for needle in ["collector.test", "x-api-key", "hdr-secret"] {
            assert!(!text.contains(needle), "{needle} in {text}");
        }
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn otlp_header_values_never_in_debug_logs_or_errors() {
    let (events, _guard) = Events::install();
    let mut s = settings(1, 10);
    s.headers = vec![("x-api-key".to_owned(), Secret::new("hdr-secret".to_owned()))];
    let mut texts = vec![format!("{s:?}")];

    let mut bad = s.clone();
    bad.headers = vec![(
        "x-api-key".to_owned(),
        Secret::new("hdr-secret ".to_owned()),
    )];
    let any: Arc<dyn HttpClient> = ScriptedClient::new(vec![Step::Status(200)]);
    let error = OtlpExporter::new(&bad, any, None).unwrap_err();
    texts.push(format!("{error} {error:?}"));
    let config =
        Config::from_str("[management.tracing.otlp.headers]\nx-api-key = \"hdr-secret\\u0001\"")
            .unwrap();
    let error = OtlpSettings::from_config(&config).unwrap_err();
    texts.push(format!("{error} {error:?}"));

    for steps in [vec![Step::Status(503)], vec![Step::Panic]] {
        let client = ScriptedClient::new(steps);
        let exporter = exporter(&s, &client, None);
        texts.push(format!("{exporter:?}"));
        exporter.start();
        exporter.finish(span());
        sleep(Duration::from_secs(10)).await;
        exporter.shutdown().await;
        assert!(!client.requests().is_empty());
    }
    assert!(!events.exporter().is_empty());
    texts.extend(events.all().iter().map(Captured::text));
    for text in texts {
        assert!(!text.contains("hdr-secret"), "{text}");
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn plain_http_to_a_remote_host_warns_once_naming_the_key_not_the_url() {
    let (events, _guard) = Events::install();
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let mut s = settings(1, 10);
    s.endpoint = Some("http://c.test".to_owned());
    let remote = exporter(&s, &client, None);
    remote.start();
    remote.start();
    let warned = events.exporter();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert_eq!(warned[0].level, tracing::Level::WARN);
    let text = warned[0].text();
    assert!(text.contains("management.tracing.otlp.endpoint"), "{text}");
    assert!(!text.contains("c.test"), "{text}");
    remote.shutdown().await;

    s.endpoint = Some("http://127.0.0.1:4318".to_owned());
    let local = exporter(&s, &client, None);
    local.start();
    local.shutdown().await;
    assert_eq!(events.exporter().len(), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_meter_error_on_the_counters_warns_once_and_exports_anyway() {
    let (events, _guard) = Events::install();
    let registry = MeterRegistry::default();
    registry
        .gauge(
            "oxbloom.tracing.spans.dropped",
            Tags::of([("reason", "queue_full")]),
        )
        .unwrap();
    let client = ScriptedClient::new(vec![Step::Status(200)]);
    let exporter = exporter(&settings(1, 10), &client, Some(&registry));
    let warned = events.exporter();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert_eq!(warned[0].level, tracing::Level::WARN);
    exporter.start();
    exporter.finish(span());
    sleep(Duration::from_secs(1)).await;
    assert_eq!(client.spans().len(), 1);
    assert_eq!(events.exporter().len(), 1);
}
