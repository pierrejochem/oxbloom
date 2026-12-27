use std::sync::Arc;

use async_trait::async_trait;
use oxbloom_ai::{
    AiError, AiModels, ChatModel, ChatRequest, ChatResponse, DEFAULT_PROVIDER, Message,
    NamedChatModel, StopReason, Usage,
};

struct Scripted(Option<&'static str>);

#[async_trait]
impl ChatModel for Scripted {
    async fn chat(&self, _request: ChatRequest) -> Result<ChatResponse, AiError> {
        Ok(ChatResponse::new(
            Message::assistant("Hello"),
            StopReason::End,
            Usage::default(),
            "m",
        ))
    }

    fn model(&self) -> Option<&str> {
        self.0
    }
}

fn named(name: &str) -> NamedChatModel {
    NamedChatModel::new(name, Arc::new(Scripted(None)))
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
    let models = AiModels::new(vec![NamedChatModel::new(
        "a",
        Arc::new(Scripted(Some("m-1"))),
    )])
    .unwrap();
    let model = models.get("a").unwrap();
    assert_eq!(model.kind(), "custom");
    assert_eq!(model.model(), Some("m-1"));
}
