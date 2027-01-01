#[cfg(any(feature = "openai", feature = "anthropic"))]
use std::borrow::Cow;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;
#[cfg(any(feature = "openai", feature = "anthropic"))]
use serde_json::Map;
use serde_json::Value;

use crate::Schema;
use crate::chat::shown_model;

/// A tool a model may call: its name, what it does and what its arguments look like.
///
/// `Debug` shows the name only.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::{ChatRequest, Schema, ToolSpec};
///
/// #[derive(Schema)]
/// struct Args {
///     city: String,
/// }
///
/// let tool = ToolSpec::new::<Args>("weather", "The weather of a city");
/// let request = ChatRequest::user("Rain in Hamburg?").tool(tool);
/// assert_eq!(request.tools[0].input_schema["required"][0], "city");
/// ```
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct ToolSpec {
    /// The name, `[a-zA-Z0-9_-]{1,64}`, once in a request.
    pub name: String,
    /// What the tool does; the model reads it.
    pub description: String,
    /// The JSON schema of the arguments, an object.
    pub input_schema: Value,
}

impl ToolSpec {
    /// A tool whose arguments are an `A`.
    ///
    /// ```
    /// use oxbloom_ai::ToolSpec;
    /// # use oxbloom_ai::Schema;
    /// # #[derive(Schema)]
    /// # struct Args {}
    /// assert_eq!(ToolSpec::new::<Args>("now", "The time").name, "now");
    /// ```
    pub fn new<A: Schema>(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema: A::schema(),
        }
    }
}

impl fmt::Debug for ToolSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolSpec")
            .field("name", &shown_model(&self.name))
            .finish_non_exhaustive()
    }
}

/// A call of a tool that a model asks for.
///
/// The name and the arguments come from the model: treat them as untrusted input. `Debug` shows
/// the name only.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::ToolCall;
///
/// let call = ToolCall::new("call-1", "weather", serde_json::json!({"city": "Hamburg"}));
/// assert_eq!(call.input["city"], "Hamburg");
/// ```
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct ToolCall {
    /// What the result has to name.
    pub id: String,
    /// The name of the tool.
    pub name: String,
    /// The arguments. If the model wrote text that is no JSON, that text as a string. A provider
    /// takes only an object, so a call with anything else is sent back with `{}`.
    pub input: Value,
}

impl ToolCall {
    /// The arguments as a provider takes them back: an object.
    #[cfg(any(feature = "openai", feature = "anthropic"))]
    pub(crate) fn sent_input(&self) -> Cow<'_, Value> {
        if self.input.is_object() {
            Cow::Borrowed(&self.input)
        } else {
            Cow::Owned(Value::Object(Map::new()))
        }
    }

    /// A call.
    ///
    /// ```
    /// let call = oxbloom_ai::ToolCall::new("1", "now", serde_json::json!({}));
    /// assert_eq!(call.name, "now");
    /// ```
    pub fn new(id: impl Into<String>, name: impl Into<String>, input: Value) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            input,
        }
    }
}

impl fmt::Debug for ToolCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolCall")
            .field("id_len", &self.id.len())
            .field("name", &shown_model(&self.name))
            .finish_non_exhaustive()
    }
}

/// The result of a [`ToolCall`], sent back to the model in a user message.
///
/// `Debug` shows lengths only.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::{Message, ToolResult};
///
/// let message = Message::tool_results([ToolResult::new("call-1", "rain")]);
/// assert_eq!(message.content.len(), 1);
/// ```
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct ToolResult {
    /// The id of the call.
    pub id: String,
    /// What the tool returned, as text.
    pub content: String,
    /// Whether the tool failed. The OpenAI protocol has no field for it.
    pub is_error: bool,
}

impl ToolResult {
    /// The result of a call that worked.
    ///
    /// ```
    /// assert!(!oxbloom_ai::ToolResult::new("1", "12:00").is_error);
    /// ```
    pub fn new(id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            content: content.into(),
            is_error: false,
        }
    }

    /// The result of a call that failed. The model reads `content`, so it must not hold what the
    /// model may not see.
    ///
    /// ```
    /// assert!(oxbloom_ai::ToolResult::error("1", "no such city").is_error);
    /// ```
    pub fn error(id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            is_error: true,
            ..Self::new(id, content)
        }
    }
}

impl fmt::Debug for ToolResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolResult")
            .field("id_len", &self.id.len())
            .field("content_len", &self.content.len())
            .field("is_error", &self.is_error)
            .finish()
    }
}

/// The text for the model, or nothing when the call failed.
type Called = Pin<Box<dyn Future<Output = Result<String, ()>> + Send>>;

/// A tool Oxbloom can run: what the model is told about it and the async function behind it.
///
/// `Debug` shows the name only.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::{Schema, Tool};
///
/// #[derive(Schema, serde::Deserialize)]
/// struct Args {
///     city: String,
/// }
///
/// let tool = Tool::new("weather", "The weather of a city", |args: Args| async move {
///     Ok::<_, std::io::Error>(format!("rain in {}", args.city))
/// });
/// assert_eq!(tool.spec().name, "weather");
/// ```
#[derive(Clone)]
pub struct Tool {
    spec: ToolSpec,
    run: Arc<dyn Fn(Value) -> Called + Send + Sync>,
}

impl Tool {
    /// A tool that runs `handler`. The arguments of a call are read as an `A`; a result that is
    /// a string is sent as it is, any other as JSON. The error of the handler is dropped: a
    /// handler that wants it logged logs it itself.
    ///
    /// ```
    /// use oxbloom_ai::Tool;
    /// # use oxbloom_ai::Schema;
    /// # #[derive(Schema, serde::Deserialize)]
    /// # struct Args {}
    /// let tool = Tool::new("now", "The time", |_: Args| async { Ok::<_, ()>("12:00") });
    /// assert_eq!(tool.spec().description, "The time");
    /// ```
    pub fn new<A, R, E, F, Fut>(
        name: impl Into<String>,
        description: impl Into<String>,
        handler: F,
    ) -> Self
    where
        A: Schema + DeserializeOwned + Send + 'static,
        R: Serialize,
        E: 'static,
        F: Fn(A) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R, E>> + Send + 'static,
    {
        let run = move |input: Value| -> Called {
            // `serde` would also read a struct from an array, which no schema allows.
            let args = match input {
                Value::Object(_) => serde_json::from_value::<A>(input).ok(),
                _ => None,
            };
            let running = args.map(&handler);
            Box::pin(async move {
                let result = running.ok_or(())?.await.map_err(drop)?;
                match serde_json::to_value(result) {
                    Ok(Value::String(text)) => Ok(text),
                    Ok(value) => Ok(value.to_string()),
                    Err(_) => Err(()),
                }
            })
        };
        Self {
            spec: ToolSpec::new::<A>(name, description),
            run: Arc::new(run),
        }
    }

    /// What the model is told about the tool.
    ///
    /// ```
    /// use oxbloom_ai::Tool;
    /// # use oxbloom_ai::Schema;
    /// # #[derive(Schema, serde::Deserialize)]
    /// # struct Args {}
    /// let tool = Tool::new("now", "The time", |_: Args| async { Ok::<_, ()>("12:00") });
    /// assert_eq!(tool.spec().input_schema["type"], "object");
    /// ```
    pub fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    pub(crate) async fn call(&self, input: Value) -> Result<String, ()> {
        (self.run)(input).await
    }
}

impl fmt::Debug for Tool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tool")
            .field("name", &shown_model(&self.spec.name))
            .finish_non_exhaustive()
    }
}

/// A type with tools among its methods; [`#[tools]`](macro@crate::tools) implements it.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_ai::{Tool, Tools};
///
/// struct Nothing;
///
/// impl Tools for Nothing {
///     fn tools(self: Arc<Self>) -> Vec<Tool> {
///         Vec::new()
///     }
/// }
///
/// assert!(Arc::new(Nothing).tools().is_empty());
/// ```
pub trait Tools {
    /// The tools, which share the instance.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use oxbloom_ai::{ToolLoop, Tools};
    /// fn with<'a>(tools: ToolLoop<'a>, service: Arc<impl Tools>) -> ToolLoop<'a> {
    ///     tools.tools(service.tools())
    /// }
    /// ```
    fn tools(self: Arc<Self>) -> Vec<Tool>;
}
