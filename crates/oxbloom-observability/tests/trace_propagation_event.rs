//! The debug event of `TracePropagation`. This test has its own test binary because it
//! captures events: the test installs its subscriber before the first event, and nothing here
//! installs the global subscriber.

use std::sync::{Arc, Mutex};

use http::{HeaderMap, StatusCode};
use oxbloom_http_client::{HttpClient, HttpClientError, InterceptedClient, Request, Response};
use oxbloom_observability::{TraceContext, TracePropagation};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

const SECRET_URL: &str = "https://api.example.test/secret-path?token=hunter2";

struct Stub;

#[async_trait::async_trait]
impl HttpClient for Stub {
    async fn execute(&self, _: Request) -> Result<Response, HttpClientError> {
        Ok(Response::new(StatusCode::OK, HeaderMap::new(), Vec::new()))
    }
}

/// One captured event: level, target and every field rendered as text.
#[derive(Clone, Debug)]
struct Captured {
    level: Level,
    target: String,
    fields: Vec<(String, String)>,
}

#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<Captured>>>);

struct Collect(Vec<(String, String)>);

impl Visit for Collect {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name().to_owned(), format!("{value:?}")));
    }
}

impl<S: Subscriber> Layer<S> for Events {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut collect = Collect(Vec::new());
        event.record(&mut collect);
        self.0.lock().unwrap().push(Captured {
            level: *event.metadata().level(),
            target: event.metadata().target().to_owned(),
            fields: collect.0,
        });
    }
}

#[test]
fn the_debug_event_has_ids_and_method_but_never_the_url() {
    let events = Events::default();
    let subscriber = tracing_subscriber::registry().with(events.clone());
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let root = TraceContext::new_root();
    tracing::subscriber::with_default(subscriber, || {
        rt.block_on(root.clone().scope(async {
            let client =
                InterceptedClient::new(Arc::new(Stub)).with(Arc::new(TracePropagation::new()));
            let request = Request::post(SECRET_URL)
                .header("authorization", "Bearer topsecret")
                .header("tracestate", "caller=hidden");
            client.execute(request).await.unwrap();
        }))
    });
    let events = events.0.lock().unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!(event.level, Level::DEBUG);
    assert_eq!(event.target, "oxbloom::trace");
    let field = |name: &str| {
        event
            .fields
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.trim_matches('"').to_owned())
            .unwrap_or_else(|| panic!("no field {name}: {event:?}"))
    };
    assert_eq!(field("trace_id"), root.trace_id.to_string());
    let span_id = field("client_span_id");
    assert_eq!(span_id.len(), 16);
    assert_ne!(span_id, root.span_id.to_string());
    assert_eq!(field("method"), "POST");
    let names: Vec<_> = event.fields.iter().map(|(n, _)| n.as_str()).collect();
    for name in &names {
        assert!(
            ["message", "trace_id", "client_span_id", "method"].contains(name),
            "unexpected field {name}"
        );
    }
    for (_, value) in &event.fields {
        for forbidden in ["example.test", "secret", "hunter2", "topsecret", "hidden"] {
            assert!(!value.contains(forbidden), "{value}");
        }
    }
}
