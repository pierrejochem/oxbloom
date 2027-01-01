use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{AiError, ChatStream, ContentPart, Message, Role, Schema, ToolCall, ToolSpec};

/// A request to a model. `Debug` output shows no content.
///
/// ```
/// use oxbloom_ai::ChatRequest;
///
/// let request = ChatRequest::user("What is a bloom filter?")
///     .system("Answer in one sentence.")
///     .max_tokens(200);
/// assert_eq!(request.messages.len(), 1);
/// ```
#[derive(Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct ChatRequest {
    /// The instructions for the model.
    pub system: Option<String>,
    /// The conversation, oldest message first.
    pub messages: Vec<Message>,
    /// The model to use instead of the configured one.
    pub model: Option<String>,
    /// The most tokens the reply may have.
    pub max_tokens: Option<u32>,
    /// The sampling temperature.
    pub temperature: Option<f32>,
    /// The tools the model may call. See [`ChatResponse::tool_calls`]; [`ToolLoop`](crate::ToolLoop) runs them.
    pub tools: Vec<ToolSpec>,
    /// The JSON schema the reply has to follow, an object. See [`ChatRequest::output`].
    pub output: Option<Value>,
}

impl ChatRequest {
    /// An empty request.
    ///
    /// ```
    /// use oxbloom_ai::ChatRequest;
    ///
    /// assert!(ChatRequest::new().messages.is_empty());
    /// ```
    pub fn new() -> Self {
        Self::default()
    }

    /// A request with one user message.
    ///
    /// ```
    /// use oxbloom_ai::ChatRequest;
    ///
    /// assert_eq!(ChatRequest::user("Hi").messages[0].text(), "Hi");
    /// ```
    pub fn user(text: impl Into<String>) -> Self {
        Self::new().message(Message::user(text))
    }

    /// Sets the instructions for the model.
    ///
    /// ```
    /// use oxbloom_ai::ChatRequest;
    ///
    /// let request = ChatRequest::new().system("Be brief.");
    /// assert_eq!(request.system.as_deref(), Some("Be brief."));
    /// ```
    pub fn system(mut self, system: impl Into<String>) -> Self {
        self.system = Some(system.into());
        self
    }

    /// Adds a message at the end of the conversation.
    ///
    /// ```
    /// use oxbloom_ai::{ChatRequest, Message};
    ///
    /// let request = ChatRequest::user("Hi")
    ///     .message(Message::assistant("Hello"))
    ///     .message(Message::user("Bye"));
    /// assert_eq!(request.messages.len(), 3);
    /// ```
    pub fn message(mut self, message: Message) -> Self {
        self.messages.push(message);
        self
    }

    /// Uses this model instead of the configured one.
    ///
    /// ```
    /// use oxbloom_ai::ChatRequest;
    ///
    /// let request = ChatRequest::new().model("some-model");
    /// assert_eq!(request.model.as_deref(), Some("some-model"));
    /// ```
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Limits the tokens of the reply.
    ///
    /// ```
    /// use oxbloom_ai::ChatRequest;
    ///
    /// assert_eq!(ChatRequest::new().max_tokens(100).max_tokens, Some(100));
    /// ```
    pub fn max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Sets the sampling temperature.
    ///
    /// ```
    /// use oxbloom_ai::ChatRequest;
    ///
    /// assert_eq!(ChatRequest::new().temperature(0.2).temperature, Some(0.2));
    /// ```
    pub fn temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Lets the model call `tool`.
    ///
    /// ```
    /// use oxbloom_ai::{ChatRequest, Schema, ToolSpec};
    ///
    /// #[derive(Schema)]
    /// struct Args {}
    ///
    /// let request = ChatRequest::user("What time is it?")
    ///     .tool(ToolSpec::new::<Args>("now", "The time"));
    /// assert_eq!(request.tools.len(), 1);
    /// ```
    pub fn tool(mut self, tool: ToolSpec) -> Self {
        self.tools.push(tool);
        self
    }

    /// Asks for a reply in the shape of `T`; read it with [`ChatResponse::parse`].
    ///
    /// `T` has to be an object, else the call is [`AiError::InvalidRequest`]. A server that does
    /// not know the schema may ignore it.
    ///
    /// ```
    /// use oxbloom_ai::{ChatRequest, Schema};
    ///
    /// #[derive(Schema)]
    /// struct City {
    ///     name: String,
    /// }
    ///
    /// let request = ChatRequest::user("Where is the Elbe?").output::<City>();
    /// assert!(request.output.is_some());
    /// ```
    pub fn output<T: Schema>(mut self) -> Self {
        self.output = Some(T::schema());
        self
    }

    /// What every adapter refuses before it sends: a bad or double tool name, a schema that is
    /// not an object, and a tool part in a message of the wrong role.
    #[cfg_attr(not(any(feature = "openai", feature = "anthropic")), allow(dead_code))]
    pub(crate) fn check(&self) -> Result<(), AiError> {
        let is_object = |schema: &Value| schema.get("type").is_some_and(|t| t == "object");
        let is_name = |name: &str| {
            let allowed = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
            (1..=64).contains(&name.len()) && name.bytes().all(allowed)
        };
        let mut names = HashSet::new();
        let tools_fit = self.tools.iter().all(|tool| {
            is_name(&tool.name) && names.insert(&tool.name) && is_object(&tool.input_schema)
        });
        let parts_fit = self.messages.iter().all(|message| {
            message.content.iter().all(|part| match part {
                ContentPart::ToolUse(_) => message.role == Role::Assistant,
                ContentPart::ToolResult(_) => message.role == Role::User,
                _ => true,
            })
        });
        if tools_fit && parts_fit && self.output.as_ref().is_none_or(is_object) {
            Ok(())
        } else {
            Err(AiError::InvalidRequest)
        }
    }
}

impl fmt::Debug for ChatRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatRequest")
            .field("system_len", &self.system.as_ref().map(String::len))
            .field("messages", &self.messages)
            .field("model", &self.model)
            .field("max_tokens", &self.max_tokens)
            .field("temperature", &self.temperature)
            .field("tools", &self.tools)
            .field("output", &self.output.is_some())
            .finish()
    }
}

/// Why the model stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StopReason {
    /// The reply is complete.
    End,
    /// The token limit was reached; the reply is cut.
    MaxTokens,
    /// A stop sequence was written.
    StopSequence,
    /// The model asks for a tool.
    ToolUse,
    /// The model refused to answer.
    Refusal,
    /// Any other reason.
    Other,
}

/// The tokens a call used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Usage {
    /// The tokens of the request.
    pub input_tokens: u64,
    /// The tokens of the reply.
    pub output_tokens: u64,
}

impl Usage {
    /// The usage of one call.
    ///
    /// ```
    /// use oxbloom_ai::Usage;
    ///
    /// assert_eq!(Usage::new(3, 4).output_tokens, 4);
    /// ```
    pub fn new(input_tokens: u64, output_tokens: u64) -> Self {
        Self {
            input_tokens,
            output_tokens,
        }
    }
}

/// The reply of a model. It converts into a [`Message`], to send it back in the next request.
/// `Debug` output shows no content.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct ChatResponse {
    /// The message of the model, with the role [`Role::Assistant`](crate::Role::Assistant).
    pub message: Message,
    /// Why the model stopped.
    pub stop_reason: StopReason,
    /// The tokens the call used. The adapter for Anthropic adds up the attempts of a refusal
    /// fallback, also one that is not billed.
    pub usage: Usage,
    /// The model that answered.
    pub model: String,
}

impl ChatResponse {
    /// A reply, as a provider or a test builds it.
    ///
    /// ```
    /// use oxbloom_ai::{ChatResponse, Message, StopReason, Usage};
    ///
    /// let response =
    ///     ChatResponse::new(Message::assistant("Hello"), StopReason::End, Usage::new(1, 2), "m");
    /// let history: Message = response.into();
    /// assert_eq!(history.text(), "Hello");
    /// ```
    pub fn new(
        message: Message,
        stop_reason: StopReason,
        usage: Usage,
        model: impl Into<String>,
    ) -> Self {
        Self {
            message,
            stop_reason,
            usage,
            model: model.into(),
        }
    }

    /// The text of the reply.
    ///
    /// ```
    /// use oxbloom_ai::{ChatResponse, Message, StopReason, Usage};
    ///
    /// let response =
    ///     ChatResponse::new(Message::assistant("Hello"), StopReason::End, Usage::default(), "m");
    /// assert_eq!(response.text(), "Hello");
    /// ```
    pub fn text(&self) -> String {
        self.message.text()
    }

    /// The tool calls the model asks for, in order.
    ///
    /// ```
    /// use oxbloom_ai::{ChatResponse, Message, StopReason, Usage};
    ///
    /// let message = Message::assistant("No tools");
    /// let reply = ChatResponse::new(message, StopReason::End, Usage::default(), "m");
    /// assert_eq!(reply.tool_calls().count(), 0);
    /// ```
    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.message.content.iter().filter_map(|part| match part {
            ContentPart::ToolUse(call) => Some(call),
            _ => None,
        })
    }

    /// The reply as a `T`, after [`ChatRequest::output`].
    ///
    /// [`AiError::Output`] if the model did not finish (its stop reason is not
    /// [`StopReason::End`]) or the text is not a `T`.
    ///
    /// ```
    /// use oxbloom_ai::{ChatResponse, Message, StopReason, Usage};
    ///
    /// #[derive(serde::Deserialize)]
    /// struct City {
    ///     name: String,
    /// }
    ///
    /// let message = Message::assistant(r#"{"name":"Hamburg"}"#);
    /// let reply = ChatResponse::new(message, StopReason::End, Usage::default(), "m");
    /// assert_eq!(reply.parse::<City>()?.name, "Hamburg");
    /// # Ok::<(), oxbloom_ai::AiError>(())
    /// ```
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T, AiError> {
        if self.stop_reason != StopReason::End {
            return Err(AiError::Output);
        }
        serde_json::from_str(&self.text()).map_err(|_| AiError::Output)
    }
}

impl From<ChatResponse> for Message {
    fn from(response: ChatResponse) -> Self {
        response.message
    }
}

impl fmt::Debug for ChatResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatResponse")
            .field("message", &self.message)
            .field("stop_reason", &self.stop_reason)
            .field("usage", &self.usage)
            .field("model", &shown_model(&self.model))
            .finish()
    }
}

/// The most characters of a model name in a span or in `Debug` output.
const MAX_MODEL_NAME: usize = 128;

/// A model name as it is logged. It may come from a server, so it is cut and has no control
/// characters and no format characters, such as those that change the direction of the text.
pub(crate) fn shown_model(model: &str) -> String {
    model
        .chars()
        .filter(|&c| !c.is_control() && !is_format(c))
        .take(MAX_MODEL_NAME)
        .collect()
}

/// Whether `c` is a line or paragraph separator, or in the Unicode category `Cf` (format), which
/// has the bidirectional controls.
fn is_format(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}'
        | '\u{890}'..='\u{891}' | '\u{8e2}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
        | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}' | '\u{13430}'..='\u{1343f}'
        | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

/// A model that answers chat requests. An application adds its own provider by implementing it.
///
/// ```
/// use async_trait::async_trait;
/// use oxbloom_ai::{
///     AiError, ChatModel, ChatRequest, ChatResponse, Message, StopReason, Usage,
/// };
///
/// struct Echo;
///
/// #[async_trait]
/// impl ChatModel for Echo {
///     async fn chat(&self, request: ChatRequest) -> Result<ChatResponse, AiError> {
///         let last = request.messages.last().ok_or(AiError::InvalidRequest)?;
///         Ok(ChatResponse::new(
///             Message::assistant(last.text()),
///             StopReason::End,
///             Usage::default(),
///             "echo",
///         ))
///     }
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), AiError> {
/// let reply = Echo.chat(ChatRequest::user("Hi")).await?;
/// assert_eq!(reply.text(), "Hi");
/// assert_eq!((Echo.kind(), Echo.model()), ("custom", None));
/// # Ok(())
/// # }
/// ```
#[async_trait]
pub trait ChatModel: Send + Sync {
    /// Sends the conversation and waits for the whole reply.
    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse, AiError>;

    /// Sends `request` and returns as soon as the provider has accepted it; the answer is read
    /// from the stream while it is written. A model without streaming returns
    /// [`AiError::Unsupported`].
    ///
    /// # Errors
    ///
    /// The errors of [`chat`](Self::chat); a failure after the start is an item of the stream.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_ai::{AiError, ChatModel, ChatRequest, ChatResponse};
    ///
    /// struct Buffered;
    ///
    /// #[async_trait::async_trait]
    /// impl ChatModel for Buffered {
    ///     async fn chat(&self, _request: ChatRequest) -> Result<ChatResponse, AiError> {
    ///         Err(AiError::Unavailable)
    ///     }
    /// }
    ///
    /// # tokio::runtime::Builder::new_current_thread().build()?.block_on(async {
    /// let result = Buffered.stream(ChatRequest::user("Hi")).await;
    /// assert_eq!(result.err(), Some(AiError::Unsupported));
    /// # });
    /// # Ok::<(), std::io::Error>(())
    /// ```
    async fn stream(&self, request: ChatRequest) -> Result<ChatStream, AiError> {
        drop(request);
        Err(AiError::Unsupported)
    }

    /// The kind of provider, for the span of a call.
    fn kind(&self) -> &str {
        "custom"
    }

    /// The configured model, for the span of a failed call.
    fn model(&self) -> Option<&str> {
        None
    }
}

/// A model and the name it is selected by.
#[derive(Clone)]
#[non_exhaustive]
pub struct NamedChatModel {
    /// The name of the provider.
    pub name: String,
    /// The model.
    pub model: Arc<dyn ChatModel>,
}

impl NamedChatModel {
    /// Gives `model` a name.
    ///
    /// ```
    /// use std::sync::Arc;
    /// # use async_trait::async_trait;
    /// use oxbloom_ai::{AiError, ChatModel, ChatRequest, ChatResponse, NamedChatModel};
    ///
    /// # struct Local;
    /// # #[async_trait]
    /// # impl ChatModel for Local {
    /// #     async fn chat(&self, _: ChatRequest) -> Result<ChatResponse, AiError> {
    /// #         Err(AiError::Unsupported)
    /// #     }
    /// # }
    /// let named = NamedChatModel::new("local", Arc::new(Local));
    /// assert_eq!(named.name, "local");
    /// ```
    pub fn new(name: impl Into<String>, model: Arc<dyn ChatModel>) -> Self {
        Self {
            name: name.into(),
            model,
        }
    }
}

/// Supplies the models an application adds to the configured ones.
///
/// ```
/// use std::sync::Arc;
/// # use async_trait::async_trait;
/// use oxbloom_ai::{
///     AiError, ChatModel, ChatModelSource, ChatRequest, ChatResponse, NamedChatModel,
/// };
///
/// # struct Local;
/// # #[async_trait]
/// # impl ChatModel for Local {
/// #     async fn chat(&self, _: ChatRequest) -> Result<ChatResponse, AiError> {
/// #         Err(AiError::Unsupported)
/// #     }
/// # }
/// struct OwnModels;
///
/// impl ChatModelSource for OwnModels {
///     fn chat_models(&self) -> Vec<NamedChatModel> {
///         vec![NamedChatModel::new("local", Arc::new(Local))]
///     }
/// }
///
/// assert_eq!(OwnModels.chat_models().len(), 1);
/// ```
pub trait ChatModelSource: Send + Sync {
    /// The models and their names.
    fn chat_models(&self) -> Vec<NamedChatModel>;
}
