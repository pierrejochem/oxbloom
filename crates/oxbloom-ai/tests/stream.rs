//! `ChatStream`, `ChatEvent` and `ChatModel::stream`.

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::stream;
use oxbloom_ai::{
    AiError, AiModels, ChatEvent, ChatModel, ChatRequest, ChatResponse, ChatStream, ContentPart,
    Message, NamedChatModel, StopReason, Usage,
};

fn end() -> ChatEvent {
    ChatEvent::End(ChatResponse::new(
        Message::assistant("s3cret"),
        StopReason::End,
        Usage::default(),
        "m",
    ))
}

fn text(text: &str) -> ChatEvent {
    ChatEvent::Text(text.to_owned())
}

async fn all(mut stream: ChatStream) -> Vec<Result<ChatEvent, AiError>> {
    let mut items = Vec::new();
    while let Some(item) = stream.next().await {
        items.push(item);
    }
    items
}

fn scripted(items: Vec<Result<ChatEvent, AiError>>) -> ChatStream {
    ChatStream::new(stream::iter(items))
}

#[tokio::test]
async fn nothing_follows_end_or_an_error() {
    let items = all(scripted(vec![Ok(text("a")), Ok(end()), Ok(text("late"))])).await;
    assert_eq!(items, [Ok(text("a")), Ok(end())]);
    let items = all(scripted(vec![Err(AiError::Timeout), Ok(end())])).await;
    assert_eq!(items, [Err(AiError::Timeout)]);
}

#[tokio::test]
async fn a_source_without_end_gives_unavailable() {
    let items = all(scripted(vec![Ok(text("half"))])).await;
    assert_eq!(items, [Ok(text("half")), Err(AiError::Unavailable)]);
}

#[test]
fn debug_of_an_event_never_shows_text() {
    let part = ChatEvent::Part(ContentPart::Provider {
        kind: "anthropic".into(),
        value: serde_json::json!({"thinking": "s3cret"}),
    });
    for event in [text("s3cret"), part, end()] {
        let shown = format!("{event:?}");
        assert!(!shown.contains("s3cret"), "{shown}");
    }
    let shown = format!("{:?}", scripted(vec![Ok(text("s3cret"))]));
    assert!(!shown.contains("s3cret"), "{shown}");
}

struct Plain;

#[async_trait]
impl ChatModel for Plain {
    async fn chat(&self, _: ChatRequest) -> Result<ChatResponse, AiError> {
        panic!("a stream must never be imitated with `chat`")
    }
}

struct Streaming;

#[async_trait]
impl ChatModel for Streaming {
    async fn chat(&self, _: ChatRequest) -> Result<ChatResponse, AiError> {
        Err(AiError::Unavailable)
    }

    async fn stream(&self, _: ChatRequest) -> Result<ChatStream, AiError> {
        Ok(scripted(vec![Ok(text("a")), Ok(end())]))
    }
}

#[tokio::test]
async fn a_model_without_stream_says_unsupported() {
    let result = Plain.stream(ChatRequest::user("hi")).await;
    assert_eq!(result.err(), Some(AiError::Unsupported));
}

#[tokio::test]
async fn a_registered_model_still_streams() {
    let models = AiModels::new(vec![NamedChatModel::new("s", Arc::new(Streaming))]).unwrap();
    let model = models.get("s").unwrap();
    let stream = model.stream(ChatRequest::user("hi")).await.unwrap();
    assert_eq!(all(stream).await, [Ok(text("a")), Ok(end())]);
}
