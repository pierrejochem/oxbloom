//! The span `ai.chat` that each call through `AiModels` gets.
//!
//! The interest in a callsite belongs to the process, so the tests take turns ([`turn`]).

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use oxbloom_ai::{
    AiEmbeddings, AiError, AiModels, ChatEvent, ChatModel, ChatRequest, ChatResponse, ChatStream,
    ContentPart, EmbeddingModel, EmbeddingRequest, EmbeddingResponse, Message, NamedChatModel,
    NamedEmbeddingModel, Role, Schema, StopReason, Tool, ToolCall, ToolLoop, ToolResult, ToolSpec,
    Usage,
};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Instrument as _, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

#[derive(Schema)]
#[allow(dead_code)]
struct Lookup {
    /// s3cret-schema
    query: String,
}

/// A reply with a text and a tool call.
fn answer_with_a_call() -> Message {
    let call = ToolCall::new("t1", "lookup", serde_json::json!({"query": "s3cret-args"}));
    Message::new(
        Role::Assistant,
        vec![
            ContentPart::Text("s3cret-reply".into()),
            ContentPart::ToolUse(call),
        ],
    )
}

struct Scripted {
    model: Option<&'static str>,
    reply: Result<&'static str, AiError>,
}

#[async_trait]
impl ChatModel for Scripted {
    async fn chat(&self, _request: ChatRequest) -> Result<ChatResponse, AiError> {
        tracing::info!("inside the model");
        tokio::time::sleep(Duration::from_millis(20)).await;
        let model = self.reply.clone()?;
        Ok(ChatResponse::new(
            answer_with_a_call(),
            StopReason::MaxTokens,
            Usage::new(11, 22),
            model,
        ))
    }

    async fn stream(&self, _request: ChatRequest) -> Result<ChatStream, AiError> {
        let model = self.reply.clone()?;
        let end = ChatResponse::new(
            answer_with_a_call(),
            StopReason::End,
            Usage::new(3, 4),
            model,
        );
        Ok(ChatStream::new(futures_util::stream::iter([
            Ok(ChatEvent::Text("s3cret-reply".into())),
            Ok(ChatEvent::End(end)),
        ])))
    }

    fn model(&self) -> Option<&str> {
        self.model
    }
}

fn scripted(
    name: &str,
    model: Option<&'static str>,
    reply: Result<&'static str, AiError>,
) -> NamedChatModel {
    NamedChatModel::new(name, Arc::new(Scripted { model, reply }))
}

type Fields = BTreeMap<String, String>;

async fn turn() -> tokio::sync::MutexGuard<'static, ()> {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    TURN.lock().await
}

#[derive(Default)]
struct Seen {
    /// Name, target and fields of each span, in the order of creation.
    spans: Vec<(Id, String, String, Fields)>,
    /// The fields of each event and the name of the span it is in.
    events: Vec<(Option<String>, Fields)>,
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Seen>>);

struct Into_<'a>(&'a mut Fields);

impl Visit for Into_<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), value.into());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        self.0.insert(field.name().into(), format!("{value:?}"));
    }
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Capture {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, _: Context<'_, S>) {
        let mut fields = Fields::new();
        attrs.record(&mut Into_(&mut fields));
        let meta = attrs.metadata();
        self.0.lock().unwrap().spans.push((
            id.clone(),
            meta.name().into(),
            meta.target().into(),
            fields,
        ));
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _: Context<'_, S>) {
        let mut seen = self.0.lock().unwrap();
        let span = seen.spans.iter_mut().rev().find(|s| s.0 == *id).unwrap();
        values.record(&mut Into_(&mut span.3));
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let mut fields = Fields::new();
        event.record(&mut Into_(&mut fields));
        let span = ctx.event_span(event).map(|s| s.name().to_string());
        self.0.lock().unwrap().events.push((span, fields));
    }
}

#[tokio::test]
async fn each_call_gets_a_span_without_content() {
    let _turn = turn().await;
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let long: &'static str = format!(
        "evil\n\u{1b}[31m\u{202e}\u{200b}\u{2066}{}",
        "x".repeat(300)
    )
    .leak();
    let models = AiModels::new(vec![
        scripted("a", Some("configured"), Ok("answered")),
        scripted("b", None, Ok(long)),
        scripted("c", Some("configured"), Err(AiError::Timeout)),
    ])
    .unwrap();
    let request = || {
        ChatRequest::user("s3cret-prompt")
            .system("s3cret-system")
            .tool(ToolSpec::new::<Lookup>("lookup", "s3cret-description"))
            .message(answer_with_a_call())
            .message(Message::tool_results([ToolResult::new(
                "t1",
                "s3cret-result",
            )]))
    };

    let response = models.get("a").unwrap().chat(request()).await.unwrap();
    assert_eq!(response.message.role, Role::Assistant);
    let response = models.get("b").unwrap().chat(request()).await.unwrap();
    assert_eq!(response.model, long, "the reply itself is not changed");
    let shown = format!("{response:?}");
    assert!(shown.contains("evil[31mxxx"), "{shown}");
    assert!(!shown.contains(&"x".repeat(129)), "{shown}");
    let error = models.get("c").unwrap().chat(request()).await;
    assert_eq!(error, Err(AiError::Timeout));
    let chosen = request().model("requested");
    models.get("a").unwrap().chat(chosen).await.unwrap();

    let seen = capture.0.lock().unwrap();
    let spans: Vec<_> = seen.spans.iter().filter(|s| s.1 == "ai.chat").collect();
    assert_eq!(spans.len(), 4);
    assert!(spans.iter().all(|s| s.2 == "oxbloom::ai"));

    let field = |i: usize, name: &str| spans[i].3.get(name).map(String::as_str);
    assert_eq!(field(0, "provider"), Some("a"));
    assert_eq!(field(0, "kind"), Some("custom"));
    assert_eq!(field(0, "model"), Some("configured"));
    assert_eq!(field(0, "input_tokens"), Some("11"));
    assert_eq!(field(0, "output_tokens"), Some("22"));
    assert_eq!(field(0, "stop_reason"), Some("MaxTokens"));

    let from_server = field(1, "model").unwrap();
    assert!(from_server.starts_with("evil[31mxxx"), "{from_server}");
    assert_eq!(from_server.chars().count(), 128);

    assert_eq!(field(2, "model"), Some("configured"));
    assert_eq!(field(2, "input_tokens"), None);
    assert_eq!(field(2, "error"), Some("timeout"));
    assert_eq!(field(0, "error"), None);
    assert_eq!(field(3, "model"), Some("requested"));
    for i in 0..spans.len() {
        let duration = field(i, "duration_ms").expect("a duration");
        assert!(duration.parse::<u64>().unwrap() >= 20, "{duration}");
    }

    assert_eq!(seen.events.len(), 4, "one event per call");
    assert!(
        seen.events
            .iter()
            .all(|e| e.0.as_deref() == Some("ai.chat")),
        "the model runs inside the span"
    );
    let all = format!(
        "{:?}{:?}",
        seen.spans.iter().map(|s| &s.3).collect::<Vec<_>>(),
        seen.events
    );
    assert!(!all.contains("s3cret"), "{all}");
}

/// The fields of the only `ai.chat` span.
fn only_span(capture: &Capture) -> Fields {
    let seen = capture.0.lock().unwrap();
    let mut spans = seen.spans.iter().filter(|s| s.1 == "ai.chat");
    let fields = spans.next().expect("a span").3.clone();
    assert!(spans.next().is_none(), "one span per stream");
    fields
}

#[tokio::test]
async fn the_span_of_a_stream_lasts_until_end_and_records_usage() {
    let _turn = turn().await;
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let models = AiModels::new(vec![scripted("s", Some("configured"), Ok("answered"))]).unwrap();
    let model = models.get("s").unwrap();
    let mut stream = model
        .stream(ChatRequest::user("s3cret-prompt"))
        .await
        .unwrap();
    stream.next().await.unwrap().unwrap();
    assert_eq!(
        only_span(&capture).get("duration_ms"),
        None,
        "still running"
    );
    while let Some(event) = stream.next().await {
        event.unwrap();
    }

    let span = only_span(&capture);
    assert_eq!(span["input_tokens"], "3");
    assert_eq!(span["output_tokens"], "4");
    assert_eq!(span["stop_reason"], "End");
    assert!(span.contains_key("duration_ms"));
    assert!(!span.contains_key("error"));
    assert!(!format!("{span:?}").contains("s3cret"));
}

#[tokio::test]
async fn a_dropped_stream_records_cancelled() {
    let _turn = turn().await;
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let models = AiModels::new(vec![scripted("s", None, Ok("answered"))]).unwrap();
    let model = models.get("s").unwrap();
    let mut stream = model.stream(ChatRequest::user("hi")).await.unwrap();
    stream.next().await.unwrap().unwrap();
    drop(stream);

    let span = only_span(&capture);
    assert_eq!(span["error"], "cancelled");
    assert!(span.contains_key("duration_ms"));
}

#[tokio::test]
async fn a_stream_that_cannot_open_records_the_error() {
    let _turn = turn().await;
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let models = AiModels::new(vec![scripted("s", None, Err(AiError::Timeout))]).unwrap();
    let model = models.get("s").unwrap();
    let result = model.stream(ChatRequest::user("hi")).await;
    assert_eq!(result.err(), Some(AiError::Timeout));
    assert_eq!(only_span(&capture)["error"], "timeout");
}

/// Asks for one call of each kind and then stops.
struct Asking(Mutex<bool>);

#[async_trait]
impl ChatModel for Asking {
    async fn chat(&self, _request: ChatRequest) -> Result<ChatResponse, AiError> {
        let first = !std::mem::replace(&mut *self.0.lock().unwrap(), true);
        let parts = ["good", "bad", "no\u{202e}such", "denied"]
            .map(|name| {
                let args = serde_json::json!({"query": "TOOL-MARKER-args"});
                ContentPart::ToolUse(ToolCall::new(name, name, args))
            })
            .to_vec();
        let (parts, stop) = if first {
            (parts, StopReason::ToolUse)
        } else {
            (Vec::new(), StopReason::End)
        };
        let reply = Message::new(Role::Assistant, parts);
        Ok(ChatResponse::new(reply, stop, Usage::default(), "m"))
    }
}

#[derive(serde::Deserialize, Schema)]
#[allow(dead_code)]
struct Query {
    query: String,
}

#[tokio::test]
async fn each_tool_call_gets_a_span_without_content() {
    let _turn = turn().await;
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let ok = |name| {
        Tool::new(name, "d", |_: Query| async {
            Ok::<_, ()>("TOOL-MARKER-result")
        })
    };
    let bad = Tool::new("bad", "d", |_: Query| async {
        Err::<String, _>("TOOL-MARKER-error")
    });
    let model = Asking(Mutex::new(false));
    ToolLoop::new(&model)
        .tools([ok("good"), bad, ok("denied")])
        .approve(|call| {
            let allowed = call.name != "denied";
            async move { allowed }
        })
        .run(ChatRequest::user("hi"))
        .await
        .unwrap();

    let seen = capture.0.lock().unwrap();
    let spans: Vec<_> = seen.spans.iter().filter(|s| s.1 == "tool_call").collect();
    let shown: Vec<_> = spans
        .iter()
        .map(|s| (s.3["tool.name"].as_str(), s.3["outcome"].as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("good", "ok"),
            ("bad", "failed"),
            ("unknown", "unknown"),
            ("denied", "refused")
        ]
    );
    assert!(spans.iter().all(|s| s.2 == "oxbloom::ai"));
    assert_eq!(
        seen.events.len(),
        3,
        "a warning for each call that is not ok"
    );
    assert!(
        seen.events
            .iter()
            .all(|e| e.0.as_deref() == Some("tool_call"))
    );
    let all = format!(
        "{:?}{:?}",
        spans.iter().map(|s| &s.3).collect::<Vec<_>>(),
        seen.events
    );
    assert!(!all.contains("TOOL-MARKER"), "{all}");
    // The name of an unknown tool is the model's own text.
    assert!(!all.contains("such"), "{all}");
}

#[tokio::test]
async fn a_warning_names_its_tool_when_the_span_is_filtered_out() {
    let _turn = turn().await;
    let capture = Capture::default();
    let warnings = tracing_subscriber::filter::filter_fn(|meta| {
        meta.target() != "oxbloom::ai" || *meta.level() <= tracing::Level::WARN
    });
    let subscriber = tracing_subscriber::registry()
        .with(warnings)
        .with(capture.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let bad = Tool::new("bad", "d", |_: Query| async {
        Err::<String, _>("TOOL-MARKER-error")
    });
    let model = Asking(Mutex::new(false));
    let app = tracing::info_span!("checkout", outcome = tracing::field::Empty);
    ToolLoop::new(&model)
        .tool(bad)
        .run(ChatRequest::user("hi"))
        .instrument(app)
        .await
        .unwrap();

    let seen = capture.0.lock().unwrap();
    let app = seen.spans.iter().find(|s| s.1 == "checkout").unwrap();
    assert_eq!(app.3.get("outcome"), None, "not the span of the caller");
    let shown: Vec<_> = seen
        .events
        .iter()
        .map(|e| (e.1["tool.name"].as_str(), e.1["outcome"].as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("unknown", "unknown"),
            ("bad", "failed"),
            ("unknown", "unknown"),
            ("unknown", "unknown")
        ]
    );
}

struct Vectors(Result<(), AiError>);

#[async_trait]
impl EmbeddingModel for Vectors {
    async fn embed(&self, _: EmbeddingRequest) -> Result<EmbeddingResponse, AiError> {
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.0.clone()?;
        Ok(EmbeddingResponse::new(
            vec![vec![0.5], vec![0.25]],
            Usage::new(9, 0),
            "served",
        ))
    }
}

#[tokio::test]
async fn each_embed_call_gets_a_span_without_content() {
    let _turn = turn().await;
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let models = AiEmbeddings::new(vec![
        NamedEmbeddingModel::new("a", Arc::new(Vectors(Ok(())))),
        NamedEmbeddingModel::new("b", Arc::new(Vectors(Err(AiError::Timeout)))),
    ])
    .unwrap();
    let request = || EmbeddingRequest::new(["s3cret-one", "s3cret-two"]);
    models.get("a").unwrap().embed(request()).await.unwrap();
    let error = models
        .get("b")
        .unwrap()
        .embed(request().model("asked"))
        .await;
    assert_eq!(error.map(|_| ()), Err(AiError::Timeout));

    let seen = capture.0.lock().unwrap();
    let spans: Vec<_> = seen.spans.iter().filter(|s| s.1 == "ai.embed").collect();
    assert_eq!(spans.len(), 2);
    assert!(spans.iter().all(|s| s.2 == "oxbloom::ai"));
    let field = |i: usize, name: &str| spans[i].3.get(name).map(String::as_str);
    assert_eq!(field(0, "provider"), Some("a"));
    assert_eq!(field(0, "kind"), Some("custom"));
    assert_eq!(field(0, "model"), Some("served"));
    assert_eq!(field(0, "inputs"), Some("2"));
    assert_eq!(field(0, "input_tokens"), Some("9"));
    assert_eq!(field(0, "error"), None);
    assert_eq!(field(1, "model"), Some("asked"));
    assert_eq!(field(1, "input_tokens"), None);
    assert_eq!(field(1, "error"), Some("timeout"));
    for i in 0..2 {
        let duration = field(i, "duration_ms").expect("a duration");
        assert!(duration.parse::<u64>().unwrap() >= 20, "{duration}");
    }
    assert!(
        !format!("{:?}", seen.spans.iter().map(|s| &s.3).collect::<Vec<_>>()).contains("s3cret")
    );
}
