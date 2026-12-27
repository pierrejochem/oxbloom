use std::collections::BTreeMap;
use std::fmt::Debug;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use oxbloom_ai::{
    AiError, AiModels, ChatModel, ChatRequest, ChatResponse, DEFAULT_PROVIDER, Message,
    NamedChatModel, Role, StopReason, Usage,
};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

struct Scripted {
    model: Option<&'static str>,
    reply: Result<&'static str, AiError>,
}

#[async_trait]
impl ChatModel for Scripted {
    async fn chat(&self, _request: ChatRequest) -> Result<ChatResponse, AiError> {
        tracing::info!("inside the model");
        let model = self.reply.clone()?;
        Ok(ChatResponse::new(
            Message::assistant("s3cret-reply"),
            StopReason::MaxTokens,
            Usage::new(11, 22),
            model,
        ))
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

fn named(name: &str) -> NamedChatModel {
    scripted(name, None, Ok("m"))
}

#[test]
fn duplicate_names_are_refused() {
    let error = AiModels::new(vec![named("a"), named("a")]).unwrap_err();
    assert_eq!(error.name, "a");
    assert!(error.to_string().contains("`a`"), "{error}");
}

#[test]
fn default_model_is_the_one_named_default() {
    let without = AiModels::new(vec![named("b"), named("a")]).unwrap();
    assert!(without.default_model().is_none());
    assert!(without.get("a").is_some());
    assert!(without.get("c").is_none());
    assert_eq!(without.names().collect::<Vec<_>>(), ["a", "b"]);

    let with = AiModels::new(vec![named(DEFAULT_PROVIDER)]).unwrap();
    assert!(with.default_model().is_some());
    assert_eq!(DEFAULT_PROVIDER, "default");
}

#[test]
fn the_wrapper_keeps_kind_and_model() {
    let models = AiModels::new(vec![scripted("a", Some("m-1"), Ok("m"))]).unwrap();
    let model = models.get("a").unwrap();
    assert_eq!(model.kind(), "custom");
    assert_eq!(model.model(), Some("m-1"));
}

type Fields = BTreeMap<String, String>;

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

/// The only test of this file that calls a model: the interest in a callsite is global.
#[tokio::test]
async fn each_call_gets_a_span_without_content() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let long: &'static str = format!("evil\n\u{1b}[31m{}", "x".repeat(300)).leak();
    let models = AiModels::new(vec![
        scripted("a", Some("configured"), Ok("answered")),
        scripted("b", None, Ok(long)),
        scripted("c", Some("configured"), Err(AiError::Timeout)),
    ])
    .unwrap();
    let request = || ChatRequest::user("s3cret-prompt").system("s3cret-system");

    let response = models.get("a").unwrap().chat(request()).await.unwrap();
    assert_eq!(response.message.role, Role::Assistant);
    let response = models.get("b").unwrap().chat(request()).await.unwrap();
    assert_eq!(response.model, long, "the reply itself is not changed");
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
    assert_eq!(field(3, "model"), Some("requested"));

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
