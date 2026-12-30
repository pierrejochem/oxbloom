//! The logs of the SDK of Anthropic do not reach a `tracing` subscriber of the application.
//!
//! One test only: the global subscriber and the interest in a callsite belong to the process.

mod logs;

use std::fmt::{Debug, Write as _};
use std::sync::{Arc, Mutex};

use ::anthropic::transport::{self, AttemptOptions, TransportError};
use ::anthropic::types::beta::messages::{BetaMessageParam, MessageCreateParams};
use tracing::field::{Field, Visit};
use tracing::instrument::WithSubscriber;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

/// An event, a new span or values recorded in a span.
#[derive(Debug, Clone)]
struct Line {
    target: String,
    name: String,
    /// The name of the span it is in.
    parent: Option<String>,
    fields: String,
}

/// Keeps everything, at every level.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<Line>>>);

impl Capture {
    fn take(&self) -> Vec<Line> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

struct Text(String);

impl Visit for Text {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        write!(self.0, "{field}={value:?} ").unwrap();
    }
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Capture {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let mut text = Text(String::new());
        attrs.record(&mut text);
        let parent = ctx.span(id).unwrap().parent();
        self.0.lock().unwrap().push(Line {
            target: attrs.metadata().target().into(),
            name: attrs.metadata().name().into(),
            parent: parent.map(|span| span.name().into()),
            fields: text.0,
        });
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let mut text = Text(String::new());
        values.record(&mut text);
        let span = ctx.span(id).unwrap();
        self.0.lock().unwrap().push(Line {
            target: span.metadata().target().into(),
            name: "record".into(),
            parent: Some(span.name().into()),
            fields: text.0,
        });
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let mut text = Text(String::new());
        event.record(&mut text);
        self.0.lock().unwrap().push(Line {
            target: event.metadata().target().into(),
            name: "event".into(),
            parent: ctx.event_span(event).map(|span| span.name().into()),
            fields: text.0,
        });
    }
}

/// Nothing of the SDK and no marker, but the span of the call and what the client logs in it.
fn assert_quiet(lines: &[Line], calls_of_client: usize) {
    logs::assert_no_leak(lines, |line| &line.target);
    let count = |name: &str, target: &str, parent: Option<&str>| {
        let is_it = |line: &&Line| {
            line.name == name && line.target == target && line.parent.as_deref() == parent
        };
        lines.iter().filter(is_it).count()
    };
    assert!(count("ai.chat", "oxbloom::ai", None) > 0);
    assert_eq!(
        count("client.request", "client", Some("ai.chat")),
        calls_of_client
    );
    assert_eq!(
        count("event", "client", Some("client.request")),
        calls_of_client
    );
}

/// Answers every request of the SDK with the same reply.
struct Direct;

impl transport::HttpClient for Direct {
    async fn send(
        &self,
        _: http::Request<transport::Body>,
        _: AttemptOptions,
    ) -> Result<http::Response<transport::Body>, TransportError> {
        let body = logs::message().to_string().into_bytes();
        Ok(http::Response::new(body.into()))
    }
}

#[tokio::test]
async fn prompts_and_replies_never_reach_a_subscriber() {
    // Global, so that it also gets what a task or thread of the SDK logs.
    let global = Capture::default();
    let subscriber = tracing_subscriber::registry().with(global.clone());
    tracing::subscriber::set_global_default(subscriber).unwrap();

    logs::every_outcome().await;
    let lines = global.take();
    assert_quiet(&lines, 11);
    // What the client logs while the caller drops the call is heard, in the span of the call.
    // While the SDK drops it after its timeout, it is not.
    let dropped: Vec<_> = lines
        .iter()
        .filter(|line| line.fields.contains("client future dropped"))
        .collect();
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert!(
        dropped[0].fields.contains("dropped_by=\"caller\""),
        "{dropped:?}"
    );
    assert_eq!(dropped[0].parent.as_deref(), Some("ai.chat"));
    // The real HTTP client is heard too.
    assert!(
        lines.iter().any(|line| line.target.starts_with("hyper")),
        "{lines:?}"
    );

    // The same for streams, also the one that is dropped half-read. The client is heard while
    // its body is read.
    logs::every_stream().await;
    let lines = global.take();
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.target.starts_with("anthropic"))
            .count(),
        0
    );
    logs::assert_no_leak(&lines, |line| &line.target);
    let heard = |text: &str| {
        let in_call =
            |line: &&Line| line.fields.contains(text) && line.parent.as_deref() == Some("ai.chat");
        lines.iter().filter(in_call).count()
    };
    assert!(heard("client chunk") >= 6, "{lines:?}");

    // An application that uses the SDK itself still gets its logs, although the same callsites
    // were first reached while they were silenced. This comes before another subscriber is made,
    // because that makes `tracing` ask again who wants which callsite.
    let client = ::anthropic::ClientBuilder::new()
        .api_key("k")
        .http_client(Direct)
        .build()
        .unwrap();
    let messages = vec![BetaMessageParam::user(logs::PROMPT)];
    let params = MessageCreateParams::new(logs::MODEL, messages, 1);
    client.beta().messages().create(&params).await.unwrap();
    let lines = global.take();
    for target in ["anthropic", "anthropic::http", "anthropic::http::body"] {
        assert!(lines.iter().any(|line| line.target == target), "{target}");
    }
    assert!(lines.iter().any(|line| line.fields.contains(logs::PROMPT)));

    // The subscriber of the caller is the one that the client logs to, also if it is not global.
    let scoped = Capture::default();
    let subscriber = tracing_subscriber::registry().with(scoped.clone());
    let reply = logs::chat(vec![logs::ok()])
        .with_subscriber(subscriber)
        .await;
    assert_eq!(reply.as_deref(), Ok(logs::REPLY));
    assert_quiet(&scoped.take(), 1);
    assert!(global.take().is_empty());
}
