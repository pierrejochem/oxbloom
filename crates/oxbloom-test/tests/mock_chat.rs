//! `MockChatModel` as a stream.

#![cfg(feature = "ai")]

use oxbloom_ai::{AiError, ChatEvent, ChatModel, ChatRequest, ContentPart, Message};
use oxbloom_ai::{ChatResponse, Role, StopReason, Usage};
use oxbloom_test::MockChatModel;

async fn all(mock: &MockChatModel) -> Vec<Result<ChatEvent, AiError>> {
    let mut stream = mock.stream(ChatRequest::user("hi")).await.unwrap();
    let mut items = Vec::new();
    while let Some(item) = stream.next().await {
        items.push(item);
    }
    items
}

#[tokio::test]
async fn pieces_come_as_text_then_end_with_the_joined_text() {
    let mock = MockChatModel::new();
    mock.reply_in_pieces(&["Hel", "lo"]);
    let items = all(&mock).await;
    assert_eq!(
        items[..2],
        [
            Ok(ChatEvent::Text("Hel".into())),
            Ok(ChatEvent::Text("lo".into())),
        ]
    );
    let Ok(ChatEvent::End(end)) = &items[2] else {
        panic!("{items:?}")
    };
    assert_eq!(end.text(), "Hello");
    assert_eq!(items.len(), 3);
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn a_scripted_response_streams_its_text_and_parts() {
    let part = ContentPart::Provider {
        kind: "x".into(),
        value: serde_json::json!(1),
    };
    let message = Message::new(
        Role::Assistant,
        vec![part.clone(), ContentPart::Text("a".into())],
    );
    let response = ChatResponse::new(message, StopReason::End, Usage::new(1, 2), "m");
    let mock = MockChatModel::new();
    mock.respond(response.clone());
    assert_eq!(
        all(&mock).await,
        [
            Ok(ChatEvent::Text("a".into())),
            Ok(ChatEvent::Part(part)),
            Ok(ChatEvent::End(response)),
        ]
    );
}

#[tokio::test]
async fn fail_after_ends_with_the_error() {
    let mock = MockChatModel::new();
    mock.fail_after(&["a"], AiError::Timeout);
    assert_eq!(
        all(&mock).await,
        [Ok(ChatEvent::Text("a".into())), Err(AiError::Timeout)]
    );
    mock.fail_after(&["a"], AiError::Timeout);
    let whole = mock.chat(ChatRequest::user("hi")).await;
    assert_eq!(whole, Err(AiError::Timeout));
}

#[tokio::test]
async fn a_queued_failure_stops_the_stream_from_opening() {
    let mock = MockChatModel::new();
    mock.fail(AiError::Authentication);
    let result = mock.stream(ChatRequest::user("hi")).await;
    assert_eq!(result.err(), Some(AiError::Authentication));
}
