//! `#[tool]` on functions and `#[tools]` on impls.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use oxbloom_ai::{
    AiError, ChatModel, ChatRequest, ChatResponse, ContentPart, Message, Role, StopReason, Tool,
    ToolCall, ToolLoop, ToolResult, Tools as _, Usage, tool, tools,
};
use serde_json::{Value, json};

/// Calls `name` once with `input` and then stops.
struct Calls(Mutex<Option<ToolCall>>);

#[async_trait]
impl ChatModel for Calls {
    async fn chat(&self, _request: ChatRequest) -> Result<ChatResponse, AiError> {
        let call = self.0.lock().unwrap().take();
        let stop = match call {
            Some(_) => StopReason::ToolUse,
            None => StopReason::End,
        };
        let parts = call.map(ContentPart::ToolUse).into_iter().collect();
        let reply = Message::new(Role::Assistant, parts);
        Ok(ChatResponse::new(reply, stop, Usage::default(), "m"))
    }
}

/// The result the model gets for one call.
async fn call(tool: Tool, input: Value) -> ToolResult {
    let name = tool.spec().name.clone();
    let model = Calls(Mutex::new(Some(ToolCall::new("1", name, input))));
    let done = ToolLoop::new(&model)
        .tool(tool)
        .run(ChatRequest::user("go"))
        .await
        .unwrap();
    match &done.messages[2].content[0] {
        ContentPart::ToolResult(result) => result.clone(),
        other => panic!("{other:?}"),
    }
}

/// The weather of a city.
#[tool]
async fn weather(
    /// The city to ask about.
    city: String,
    mut days: Option<u32>,
) -> Result<String, std::io::Error> {
    let days = days.get_or_insert(1);
    Ok(format!("rain in {city} for {days}"))
}

#[tokio::test]
async fn a_function_becomes_a_tool() {
    let spec = weather_tool().spec().clone();
    assert_eq!(spec.name, "weather");
    assert_eq!(spec.description, "The weather of a city.");
    assert_eq!(
        spec.input_schema,
        json!({
            "type": "object",
            "properties": {
                "city": {"type": "string", "description": "The city to ask about."},
                "days": {"anyOf": [{"type": "integer"}, {"type": "null"}]},
            },
            "required": ["city", "days"],
            "additionalProperties": false,
        })
    );
    let result = call(weather_tool(), json!({"city": "Kiel", "days": 3})).await;
    assert_eq!(result.content, "rain in Kiel for 3");
    let result = call(weather_tool(), json!({"city": "Kiel"})).await;
    assert_eq!(result.content, "rain in Kiel for 1");
}

#[tokio::test]
async fn an_unknown_argument_fails_the_call() {
    let result = call(weather_tool(), json!({"city": "Kiel", "unit": "mm"})).await;
    assert!(result.is_error);
}

#[tokio::test]
async fn the_function_stays_callable() {
    let text = weather("Bonn".to_owned(), None).await.unwrap();
    assert_eq!(text, "rain in Bonn for 1");
}

/// The time.
#[tool]
async fn now() -> Result<&'static str, ()> {
    Ok("12:00")
}

#[tokio::test]
async fn a_tool_without_parameters() {
    assert_eq!(now_tool().spec().input_schema["properties"], json!({}));
    assert_eq!(call(now_tool(), json!({})).await.content, "12:00");
}

#[tool(name = "clock-2", description = "Another clock")]
async fn second_clock() -> std::io::Result<u8> {
    Ok(2)
}

#[tokio::test]
async fn name_and_description_can_be_given() {
    let tool = second_clock_tool();
    assert_eq!(tool.spec().name, "clock-2");
    assert_eq!(tool.spec().description, "Another clock");
    assert_eq!(call(tool, json!({})).await.content, "2");
}

/// Echoes.
#[tool]
async fn r#move(args: String, this: String, r#type: String) -> Result<String, ()> {
    Ok(format!("{args}{this}{type}", type = r#type))
}

#[tokio::test]
async fn awkward_parameter_names() {
    assert_eq!(move_tool().spec().name, "move");
    let input = json!({"args": "a", "this": "b", "type": "c"});
    assert_eq!(call(move_tool(), input).await.content, "abc");
}

struct Station {
    place: String,
}

#[tools]
impl Station {
    /// The temperature.
    #[tool]
    async fn temperature(&self, hour: u8) -> Result<String, ()> {
        Ok(format!("{}: {hour}", self.describe()))
    }

    fn describe(&self) -> &str {
        &self.place
    }

    #[cfg(any())]
    /// Never there.
    #[tool]
    async fn gone(&self, thing: NoSuchType) -> Result<(), ()> {
        Ok(())
    }

    /// Named like a method of `Arc`.
    #[tool]
    async fn clone(&self) -> Result<String, ()> {
        Ok(self.place.clone())
    }
}

#[tokio::test]
async fn methods_become_tools_in_order() {
    let station = Arc::new(Station {
        place: "Kiel".to_owned(),
    });
    let tools = Arc::clone(&station).tools();
    let names: Vec<_> = tools.iter().map(|tool| tool.spec().name.clone()).collect();
    assert_eq!(
        names,
        ["temperature", "clone"],
        "also without the cfg'd one"
    );
    assert_eq!(
        call(tools[0].clone(), json!({"hour": 7})).await.content,
        "Kiel: 7"
    );
    assert_eq!(call(tools[1].clone(), json!({})).await.content, "Kiel");
}

struct Holder<T>(T);

#[tools]
impl<T: std::fmt::Display + Send + Sync + 'static> Holder<T> {
    /// Shows it.
    #[tool(name = "show")]
    async fn shown(&self) -> Result<String, ()> {
        Ok(self.0.to_string())
    }
}

#[tokio::test]
async fn a_generic_impl_works() {
    let tools = Arc::new(Holder(5)).tools();
    assert_eq!(call(tools[0].clone(), json!({})).await.content, "5");
}
