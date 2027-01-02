//! Chat with large language models in Oxbloom, with several providers at the same time.
//!
//! A provider implements [`ChatModel`]. [`AiModels`] holds the providers of an application by
//! name. No key, prompt or reply appears in a log line, an error or `Debug` output of this crate.
//!
//! Without a feature the crate has the types, the trait and the registry and depends on no HTTP
//! client. The feature `config` reads the `ai.*` keys into an `AiSettings` and has `build_model`,
//! which builds the adapter of a configured provider. The feature `openai` adds `OpenAiModel`, the
//! adapter for the OpenAI-compatible chat protocol, and `OpenAiEmbeddings`; `anthropic` adds
//! `AnthropicModel`, the adapter for Anthropic on its official SDK. Both turn on `config`.
//!
//! Texts become vectors through [`EmbeddingModel`]; [`AiEmbeddings`] holds those providers by
//! name.
//!
//! # Examples
//!
//! ```
//! use std::sync::Arc;
//! use async_trait::async_trait;
//! use oxbloom_ai::{
//!     AiError, AiModels, ChatModel, ChatRequest, ChatResponse, Message, NamedChatModel,
//!     StopReason, Usage,
//! };
//!
//! struct Echo;
//!
//! #[async_trait]
//! impl ChatModel for Echo {
//!     async fn chat(&self, request: ChatRequest) -> Result<ChatResponse, AiError> {
//!         let text = request.messages.last().map(Message::text).unwrap_or_default();
//!         Ok(ChatResponse::new(
//!             Message::assistant(text),
//!             StopReason::End,
//!             Usage::default(),
//!             "echo",
//!         ))
//!     }
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let models = AiModels::new(vec![NamedChatModel::new("echo", Arc::new(Echo))])?;
//! let model = models.get("echo").ok_or("no such provider")?;
//! let reply = model.chat(ChatRequest::user("Hi")).await?;
//! assert_eq!(reply.text(), "Hi");
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

#[cfg(feature = "anthropic")]
mod anthropic;
#[cfg(feature = "config")]
mod build;
mod chat;
mod embedding;
mod error;
#[cfg(any(feature = "openai", feature = "anthropic"))]
mod http;
mod message;
mod models;
#[cfg(feature = "openai")]
mod openai;
#[cfg(feature = "openai")]
mod openai_embeddings;
// Only an adapter calls the retry loop.
#[cfg(any(feature = "openai", feature = "anthropic"))]
mod retry;
mod run;
mod schema;
#[cfg(feature = "config")]
mod settings;
#[cfg(feature = "openai")]
mod sse;
mod stream;
mod tool;
#[cfg(test)]
mod tool_tests;

#[cfg(feature = "anthropic")]
pub use self::anthropic::AnthropicModel;
#[cfg(feature = "config")]
pub use build::{BuildError, build_embedding_model, build_model};
pub use chat::{
    ChatModel, ChatModelSource, ChatRequest, ChatResponse, NamedChatModel, StopReason, Usage,
};
pub use embedding::{
    AiEmbeddings, DuplicateEmbeddingName, EmbeddingModel, EmbeddingModelSource, EmbeddingRequest,
    EmbeddingResponse, NamedEmbeddingModel,
};
pub use error::AiError;
pub use message::{ContentPart, Message, Role};
pub use models::{AiModels, DEFAULT_PROVIDER, DuplicateName};
#[cfg(feature = "openai")]
pub use openai::OpenAiModel;
#[cfg(feature = "openai")]
pub use openai_embeddings::OpenAiEmbeddings;
/// Derives [`Schema`](trait@Schema); see the trait.
pub use oxbloom_macros::Schema;
pub use oxbloom_macros::{tool, tools};
pub use run::{ToolLoop, ToolLoopError, ToolRun};
#[doc(hidden)]
pub use schema::__private;
pub use schema::Schema;
#[cfg(feature = "config")]
pub use settings::{
    AiSettings, Effort, EmbeddingSettings, MaxTokensField, PROPERTIES, ProviderKind,
    ProviderSettings,
};
pub use stream::{ChatEvent, ChatStream};
pub use tool::{Tool, ToolCall, ToolResult, ToolSpec, Tools};
