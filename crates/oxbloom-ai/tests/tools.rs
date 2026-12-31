//! Tool calls, tool results and structured output in the messages.

use oxbloom_ai::{
    AiError, ChatRequest, ChatResponse, ContentPart, Message, Role, Schema, StopReason, ToolCall,
    ToolResult, ToolSpec, Usage,
};
use serde_json::json;

#[derive(Schema, serde::Deserialize, Debug, PartialEq)]
struct City {
    name: String,
}

fn reply(text: &str, stop_reason: StopReason) -> ChatResponse {
    ChatResponse::new(Message::assistant(text), stop_reason, Usage::default(), "m")
}

#[test]
fn a_finished_reply_parses_into_the_type() {
    let city: City = reply(r#"{"name":"Hamburg"}"#, StopReason::End)
        .parse()
        .unwrap();
    assert_eq!(city.name, "Hamburg");
}

#[test]
fn an_unfinished_or_different_reply_is_an_output_error() {
    let whole = r#"{"name":"Hamburg"}"#;
    for (text, stop_reason) in [
        (whole, StopReason::MaxTokens),
        (whole, StopReason::Refusal),
        (whole, StopReason::ToolUse),
        ("Hamburg", StopReason::End),
        (r#"{"name":1}"#, StopReason::End),
    ] {
        assert_eq!(
            reply(text, stop_reason).parse::<City>(),
            Err(AiError::Output)
        );
    }
    assert_eq!(
        AiError::Output.to_string(),
        "the reply does not match the schema"
    );
}

#[test]
fn a_request_carries_tools_and_an_output_schema() {
    let request = ChatRequest::user("Hi")
        .tool(ToolSpec::new::<City>("weather", "The weather of a city"))
        .output::<City>();
    assert_eq!(request.tools[0].name, "weather");
    assert_eq!(request.tools[0].description, "The weather of a city");
    assert_eq!(request.tools[0].input_schema, City::schema());
    assert_eq!(request.output, Some(City::schema()));
}

#[test]
fn calls_and_results_are_content_parts() {
    let call = ToolCall::new("1", "weather", json!({"name": "Hamburg"}));
    let message = Message::new(Role::Assistant, vec![ContentPart::ToolUse(call.clone())]);
    let response = ChatResponse::new(message, StopReason::ToolUse, Usage::default(), "m");
    assert_eq!(response.tool_calls().collect::<Vec<_>>(), [&call]);
    assert_eq!(response.text(), "");

    let results =
        Message::tool_results([ToolResult::new("1", "rain"), ToolResult::error("2", "x")]);
    assert_eq!(results.role, Role::User);
    let [ContentPart::ToolResult(ok), ContentPart::ToolResult(failed)] = &results.content[..]
    else {
        panic!("two results");
    };
    assert!(!ok.is_error && ok.content == "rain" && ok.id == "1");
    assert!(failed.is_error);
}

#[test]
fn debug_shows_no_arguments_results_descriptions_or_schemas() {
    #[derive(Schema)]
    #[allow(dead_code)]
    struct Marked {
        /// SECRET
        #[serde(rename = "SECRET")]
        field: String,
    }
    let call = ToolCall::new("SECRET-id", "weather", json!({"a": "SECRET"}));
    let request = ChatRequest::user("SECRET")
        .tool(ToolSpec::new::<Marked>("weather", "SECRET"))
        .output::<Marked>()
        .message(Message::new(
            Role::Assistant,
            vec![ContentPart::ToolUse(call)],
        ))
        .message(Message::tool_results([ToolResult::new(
            "SECRET-id",
            "SECRET",
        )]));
    let shown = format!("{request:?}");
    assert!(!shown.contains("SECRET"), "{shown}");
    assert!(shown.contains("weather"), "{shown}");
}
