use serde_json::json;

use crate::{
    AiError, ChatRequest, ContentPart, Message, Role, Schema, ToolCall, ToolResult, ToolSpec,
};

struct Object;

impl Schema for Object {
    fn schema() -> serde_json::Value {
        json!({"type": "object"})
    }
}

fn with_tool(name: &str) -> ChatRequest {
    ChatRequest::user("Hi").tool(ToolSpec::new::<Object>(name, "d"))
}

#[test]
fn a_good_request_passes() {
    assert_eq!(with_tool("a_B-9").output::<Object>().check(), Ok(()));
    assert_eq!(with_tool(&"a".repeat(64)).check(), Ok(()));
}

#[test]
fn bad_tools_schemas_and_parts_are_invalid_requests() {
    let call = ContentPart::ToolUse(ToolCall::new("1", "a", json!({})));
    let result = ContentPart::ToolResult(ToolResult::new("1", "x"));
    let long = "a".repeat(65);
    for request in [
        with_tool(""),
        with_tool(&long),
        with_tool("a b"),
        with_tool("ä"),
        with_tool("a").tool(ToolSpec::new::<Object>("a", "again")),
        with_tool("a").tool(ToolSpec::new::<bool>("b", "not an object")),
        ChatRequest::user("Hi").output::<Vec<bool>>(),
        ChatRequest::new().message(Message::new(Role::User, vec![call])),
        ChatRequest::new().message(Message::new(Role::Assistant, vec![result])),
    ] {
        assert_eq!(request.check(), Err(AiError::InvalidRequest), "{request:?}");
    }
}
