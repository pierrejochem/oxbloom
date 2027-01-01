//! The loop that runs tools until the model answers.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use oxbloom_ai::{
    AiError, ChatModel, ChatRequest, ChatResponse, ContentPart, Message, Role, Schema, StopReason,
    Tool, ToolCall, ToolLoop, ToolResult, ToolSpec, Usage,
};
use serde_json::json;

#[derive(Default)]
struct Scripted {
    replies: Mutex<VecDeque<Result<ChatResponse, AiError>>>,
    requests: Mutex<Vec<ChatRequest>>,
}

impl Scripted {
    fn new(replies: impl IntoIterator<Item = Result<ChatResponse, AiError>>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().collect()),
            requests: Mutex::default(),
        }
    }

    fn requests(&self) -> Vec<ChatRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl ChatModel for Scripted {
    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse, AiError> {
        self.requests.lock().unwrap().push(request);
        let next = self.replies.lock().unwrap().pop_front();
        next.unwrap_or(Err(AiError::Unavailable))
    }
}

fn says(text: &str) -> Result<ChatResponse, AiError> {
    Ok(ChatResponse::new(
        Message::assistant(text),
        StopReason::End,
        Usage::new(1, 2),
        "m",
    ))
}

fn calls(stop: StopReason, calls: &[(&str, &str)]) -> Result<ChatResponse, AiError> {
    let parts = calls
        .iter()
        .map(|&(id, name)| ContentPart::ToolUse(ToolCall::new(id, name, json!({"city": id}))))
        .collect();
    Ok(ChatResponse::new(
        Message::new(Role::Assistant, parts),
        stop,
        Usage::new(10, 20),
        "m",
    ))
}

fn asks(list: &[(&str, &str)]) -> Result<ChatResponse, AiError> {
    calls(StopReason::ToolUse, list)
}

#[derive(Schema, serde::Deserialize)]
struct City {
    city: String,
}

type Ran = Arc<Mutex<Vec<String>>>;

/// A tool that notes the city of each run.
fn weather(ran: &Ran) -> Tool {
    let ran = Arc::clone(ran);
    Tool::new("weather", "The weather", move |args: City| {
        ran.lock().unwrap().push(args.city.clone());
        async move { Ok::<_, ()>(format!("rain in {}", args.city)) }
    })
}

fn broken() -> Tool {
    Tool::new("broken", "Fails", |_: City| async {
        Err::<String, _>("secret reason")
    })
}

#[tokio::test]
async fn runs_the_calls_and_returns_the_answer() {
    let model = Scripted::new([asks(&[("a", "weather"), ("b", "weather")]), says("done")]);
    let ran = Ran::default();
    let done = ToolLoop::new(&model)
        .tool(weather(&ran))
        .run(ChatRequest::user("Rain?"))
        .await
        .unwrap();

    assert_eq!(done.response.text(), "done");
    assert_eq!(*ran.lock().unwrap(), ["a", "b"]);
    assert_eq!(done.messages.len(), 4);
    assert_eq!(
        done.messages[2],
        Message::tool_results([
            ToolResult::new("a", "rain in a"),
            ToolResult::new("b", "rain in b")
        ])
    );
    assert_eq!(done.usage, Usage::new(11, 22));
    let requests = model.requests();
    assert_eq!(requests[0].tools, requests[1].tools);
    assert_eq!(requests[0].tools[0].name, "weather");
    assert_eq!(requests[1].messages, done.messages[..3]);
}

#[tokio::test]
async fn a_failed_and_an_unknown_call_say_only_that_they_failed() {
    let model = Scripted::new([asks(&[("a", "broken"), ("b", "nothing")]), says("sorry")]);
    let done = ToolLoop::new(&model)
        .tool(broken())
        .run(ChatRequest::user("Rain?"))
        .await
        .unwrap();
    assert_eq!(
        done.messages[2],
        Message::tool_results([
            ToolResult::error("a", "the call failed"),
            ToolResult::error("b", "the call failed")
        ])
    );
}

#[tokio::test]
async fn a_reply_without_calls_is_the_answer() {
    for stop in [StopReason::End, StopReason::ToolUse] {
        let model = Scripted::new([calls(stop, &[])]);
        let done = ToolLoop::new(&model)
            .run(ChatRequest::user("Hi"))
            .await
            .unwrap();
        assert_eq!(done.response.stop_reason, stop);
        assert_eq!(done.messages.len(), 1, "an empty reply is not kept");
    }
}

#[tokio::test]
async fn calls_of_a_cut_reply_are_not_run() {
    let model = Scripted::new([calls(StopReason::MaxTokens, &[("a", "weather")])]);
    let ran = Ran::default();
    let done = ToolLoop::new(&model)
        .tool(weather(&ran))
        .run(ChatRequest::user("Rain?"))
        .await
        .unwrap();
    assert!(ran.lock().unwrap().is_empty());
    assert_eq!(done.response.tool_calls().count(), 1);
    assert_eq!(
        done.messages.len(),
        1,
        "a call without a result is not kept"
    );
}

/// A reply as with thinking on: the provider's own block, maybe a text, and a call.
fn thinks(stop: StopReason, text: Option<&str>) -> Result<ChatResponse, AiError> {
    let mut parts = vec![ContentPart::Provider {
        kind: "anthropic".into(),
        value: json!({"type": "thinking"}),
    }];
    parts.extend(text.map(|text| ContentPart::Text(text.into())));
    let call = ToolCall::new("a", "weather", json!({"city": "a"}));
    parts.push(ContentPart::ToolUse(call));
    let reply = Message::new(Role::Assistant, parts);
    Ok(ChatResponse::new(reply, stop, Usage::default(), "m"))
}

#[tokio::test]
async fn a_reply_whose_calls_are_not_run_keeps_only_its_text() {
    for (text, kept) in [
        (None, None),
        (Some(""), None),
        (
            Some("Let me look."),
            Some(Message::assistant("Let me look.")),
        ),
    ] {
        let model = Scripted::new([thinks(StopReason::MaxTokens, text)]);
        let cut = ToolLoop::new(&model)
            .run(ChatRequest::user("Rain?"))
            .await
            .unwrap();
        assert_eq!(cut.messages.get(1), kept.as_ref(), "{text:?}");

        let model = Scripted::new([thinks(StopReason::ToolUse, text)]);
        let limit = ToolLoop::new(&model)
            .max_rounds(0)
            .run(ChatRequest::user("Rain?"))
            .await
            .unwrap_err();
        assert_eq!(limit.messages.get(1), kept.as_ref(), "{text:?}");
    }
}

#[tokio::test]
async fn stops_after_max_rounds() {
    let model = Scripted::new([asks(&[("a", "weather")]), asks(&[("b", "weather")])]);
    let ran = Ran::default();
    let error = ToolLoop::new(&model)
        .tool(weather(&ran))
        .max_rounds(1)
        .run(ChatRequest::user("Rain?"))
        .await
        .unwrap_err();
    assert_eq!(error.error, AiError::ToolRounds);
    assert_eq!(*ran.lock().unwrap(), ["a"]);
    assert_eq!(error.messages.len(), 3);
    assert_eq!(error.usage, Usage::new(20, 40));
    assert_eq!(AiError::from(error), AiError::ToolRounds);
}

#[tokio::test]
async fn the_default_is_ten_rounds() {
    let model = Scripted::new((0..12).map(|_| asks(&[("a", "weather")])));
    let ran = Ran::default();
    let error = ToolLoop::new(&model)
        .tool(weather(&ran))
        .run(ChatRequest::user("Rain?"))
        .await
        .unwrap_err();
    assert_eq!(error.error, AiError::ToolRounds);
    assert_eq!(ran.lock().unwrap().len(), 10);
    assert_eq!(model.requests().len(), 11);
}

#[tokio::test]
async fn a_model_error_keeps_the_conversation() {
    let model = Scripted::new([asks(&[("a", "weather")]), Err(AiError::Timeout)]);
    let ran = Ran::default();
    let error = ToolLoop::new(&model)
        .tool(weather(&ran))
        .run(ChatRequest::user("s3cret"))
        .await
        .unwrap_err();
    assert_eq!(error.error, AiError::Timeout);
    assert_eq!(error.to_string(), AiError::Timeout.to_string());
    assert_eq!(error.messages.len(), 3);
    assert_eq!(error.usage, Usage::new(10, 20));
    assert!(!format!("{error:?}").contains("s3cret"));
}

#[tokio::test]
async fn tools_in_the_request_or_twice_the_name_are_invalid() {
    let model = Scripted::new([says("unused")]);
    let ran = Ran::default();
    let spec = ToolSpec::new::<City>("other", "d");
    let with_tool = ToolLoop::new(&model)
        .run(ChatRequest::user("Hi").tool(spec))
        .await;
    assert_eq!(with_tool.unwrap_err().error, AiError::InvalidRequest);
    let twice = ToolLoop::new(&model)
        .tool(weather(&ran))
        .tools([weather(&ran)])
        .run(ChatRequest::user("Hi"))
        .await;
    assert_eq!(twice.unwrap_err().error, AiError::InvalidRequest);
    assert!(model.requests().is_empty());
}

#[tokio::test]
async fn a_conversation_can_go_on() {
    let model = Scripted::new([asks(&[("a", "weather")]), says("rain"), says("yes")]);
    let ran = Ran::default();
    let tools = ToolLoop::new(&model).tool(weather(&ran));
    let first = tools.run(ChatRequest::user("Rain?")).await.unwrap();
    let mut next = ChatRequest::new();
    next.messages = first.messages;
    let second = tools
        .run(next.message(Message::user("Sure?")))
        .await
        .unwrap();
    assert_eq!(second.response.text(), "yes");
    assert_eq!(second.messages.len(), 6);
}

#[test]
fn the_future_is_send() {
    fn send<T: Send>(_: &T) {}
    let model = Scripted::default();
    let tools = ToolLoop::new(&model);
    send(&tools.run(ChatRequest::user("Hi")));
}

#[tokio::test]
async fn a_refused_call_is_not_run() {
    let model = Scripted::new([
        asks(&[("a", "weather"), ("b", "weather"), ("c", "nothing")]),
        says("ok"),
    ]);
    let ran = Ran::default();
    let asked = Ran::default();
    let seen = Arc::clone(&asked);
    let done = ToolLoop::new(&model)
        .tool(weather(&ran))
        .approve(move |call| {
            seen.lock().unwrap().push(call.id.clone());
            let allowed = call.id != "a";
            async move { allowed }
        })
        .run(ChatRequest::user("Rain?"))
        .await
        .unwrap();
    assert_eq!(*ran.lock().unwrap(), ["b"]);
    assert_eq!(
        *asked.lock().unwrap(),
        ["a", "b"],
        "not for an unknown name"
    );
    assert_eq!(
        done.messages[2],
        Message::tool_results([
            ToolResult::error("a", "the call was not approved"),
            ToolResult::new("b", "rain in b"),
            ToolResult::error("c", "the call failed")
        ])
    );
}
