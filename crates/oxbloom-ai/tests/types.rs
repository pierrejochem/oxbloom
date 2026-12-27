use oxbloom_ai::{ChatRequest, ChatResponse, ContentPart, Message, Role, StopReason, Usage};
use serde_json::json;

const SECRET: &str = "s3cret-prompt";

fn provider_part() -> ContentPart {
    ContentPart::Provider {
        kind: "thinking".into(),
        value: json!({ "thinking": SECRET }),
    }
}

fn response() -> ChatResponse {
    let message = Message::new(
        Role::Assistant,
        vec![ContentPart::Text(SECRET.into()), provider_part()],
    );
    ChatResponse::new(message, StopReason::End, Usage::new(3, 4), "m-1")
}

#[test]
fn debug_output_holds_no_content() {
    let request = ChatRequest::user(SECRET)
        .system(SECRET)
        .message(response().into());
    let response = response();
    let text = ContentPart::Text(SECRET.into());
    let outputs = [
        format!("{request:?}"),
        format!("{response:?}"),
        format!("{:?}", response.message.content),
        format!("{text:?}"),
        format!("{:?}", provider_part()),
        format!("{request:#?}"),
    ];
    for output in outputs {
        assert!(!output.contains(SECRET), "{output}");
    }
    assert!(format!("{text:?}").contains("13"), "{text:?}");
    assert!(format!("{:?}", provider_part()).contains("thinking"));
}

#[test]
fn a_response_can_be_sent_back() {
    let m: Message = response().into();
    assert_eq!(m.role, Role::Assistant);
    assert_eq!(m.content.len(), 2);
}

#[test]
fn text_joins_the_text_parts_only() {
    let message = Message::new(
        Role::Assistant,
        vec![
            ContentPart::Text("Hel".into()),
            provider_part(),
            ContentPart::Text("lo".into()),
        ],
    );
    assert_eq!(message.text(), "Hello");
    assert_eq!(response().text(), SECRET);
}

#[test]
fn the_builder_sets_every_field() {
    let request = ChatRequest::new()
        .system("be brief")
        .message(Message::user("hi"))
        .message(Message::assistant("hello"))
        .model("m-2")
        .max_tokens(10)
        .temperature(0.5);
    assert_eq!(request.system.as_deref(), Some("be brief"));
    assert_eq!(request.messages.len(), 2);
    assert_eq!(request.messages[0].role, Role::User);
    assert_eq!(request.messages[1].role, Role::Assistant);
    assert_eq!(request.model.as_deref(), Some("m-2"));
    assert_eq!(request.max_tokens, Some(10));
    assert_eq!(request.temperature, Some(0.5));
}
