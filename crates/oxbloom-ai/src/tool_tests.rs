use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use crate::{
    AiError, ChatRequest, ContentPart, Message, Role, Schema, Tool, ToolCall, ToolResult, ToolSpec,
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

// The derive names `::oxbloom_ai`, which this crate cannot.
#[derive(serde::Deserialize)]
struct City {
    city: String,
}

impl Schema for City {
    fn schema() -> serde_json::Value {
        json!({"type": "object"})
    }
}

#[tokio::test]
async fn a_string_result_is_sent_as_it_is() {
    let tool = Tool::new("w", "d", |args: City| async move { Ok::<_, ()>(args.city) });
    assert_eq!(
        tool.call(json!({"city": "rain"})).await,
        Ok("rain".to_owned())
    );
}

#[tokio::test]
async fn other_results_are_json() {
    let tool = Tool::new("w", "d", |_: City| async { Ok::<_, ()>(json!({"mm": 3})) });
    let text = tool.call(json!({"city": "Kiel"})).await;
    assert_eq!(text, Ok("{\"mm\":3}".to_owned()));
}

#[tokio::test]
async fn bad_arguments_and_errors_fail() {
    let tool = Tool::new("w", "d", |args: City| async move { Ok::<_, ()>(args.city) });
    assert_eq!(tool.call(json!({})).await, Err(()));
    let failing = Tool::new("w", "d", |_: City| async { Err::<String, _>("boom") });
    assert_eq!(failing.call(json!({"city": "Kiel"})).await, Err(()));
    let unwritable = Tool::new("w", "d", |_: City| async {
        Ok::<_, ()>(std::collections::HashMap::from([((1, 2), 3)]))
    });
    assert_eq!(unwritable.call(json!({"city": "Kiel"})).await, Err(()));
}

#[tokio::test]
async fn arguments_that_are_no_object_do_not_run_the_tool() {
    let runs = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&runs);
    let tool = Tool::new("w", "d", move |args: City| {
        counted.fetch_add(1, Ordering::SeqCst);
        async move { Ok::<_, ()>(args.city) }
    });
    for input in [json!(["Kiel"]), json!(null), json!("Kiel")] {
        assert_eq!(tool.call(input).await, Err(()));
    }
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}
