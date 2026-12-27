//! The adapter for the OpenAI-compatible chat protocol, `POST {base-url}/chat/completions`.
//!
//! No `serde_json::Error` and no body leaves this module: both can quote the reply.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use oxbloom_http_client::{Body, HttpClient, Request, Response};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::http::{api_key, provider_client, temperature, transport_error};
use crate::retry::{Attempt, parse_retry_after, status_error, with_retries};
use crate::{
    AiError, ChatModel, ChatRequest, ChatResponse, ContentPart, MaxTokensField, Message,
    ProviderSettings, Role, StopReason, Usage,
};

/// A model behind the OpenAI-compatible chat protocol, of OpenAI or of any server that speaks
/// it. The `Debug` output shows no configured text.
///
/// Only the text of the messages is sent: [`ContentPart::Provider`] blocks are dropped, and so
/// is a message that has no text left. A failed connection, 429 and 503 are retried up to
/// `max-retries` times; a timeout never is.
///
/// ```
/// use oxbloom_ai::{AiSettings, ChatModel, OpenAiModel};
/// use oxbloom_config::Config;
///
/// let config = Config::from_str(
///     "[ai]\nkind = \"openai\"\nmodel = \"llama3.2\"\nbase-url = \"http://localhost:11434/v1\"",
/// )?;
/// let mut settings = AiSettings::from_config(&config)?;
/// let model = OpenAiModel::new(settings.providers.remove(0), None)?;
/// assert_eq!((model.kind(), model.model()), ("openai", Some("llama3.2")));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[non_exhaustive]
pub struct OpenAiModel {
    settings: ProviderSettings,
    client: Arc<dyn HttpClient>,
}

impl OpenAiModel {
    /// A model with its own client, built from `settings`: its timeout and response limit, no
    /// redirects, and no proxy for a loopback host. `tls` holds the trust roots and client
    /// certificate of the `ssl-bundle`; without it the platform verifier is used.
    ///
    /// # Errors
    ///
    /// Fails with [`AiError::Configuration`] if the key cannot be a header value or the client
    /// cannot be built.
    ///
    /// ```
    /// use oxbloom_ai::{AiSettings, OpenAiModel};
    /// use oxbloom_config::Config;
    ///
    /// let config =
    ///     Config::from_str("[ai]\nkind = \"openai\"\nmodel = \"m\"\napi-key = \"sk-1\"")?;
    /// let mut settings = AiSettings::from_config(&config)?;
    /// let model = OpenAiModel::new(settings.providers.remove(0), None)?;
    /// assert!(!format!("{model:?}").contains("sk-1"));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn new(
        settings: ProviderSettings,
        tls: Option<Arc<rustls::ClientConfig>>,
    ) -> Result<Self, AiError> {
        api_key(&settings)?;
        let client = provider_client(&settings, tls)?;
        Ok(Self { settings, client })
    }

    /// A model that sends through `client`. The timeout of `settings` is set on each request.
    /// The response limit, redirects and the proxy are the client's: it must not follow
    /// redirects, and it must not use a proxy when
    /// [`ProviderSettings::is_loopback`] is true.
    ///
    /// **`max_response_bytes` of `settings` has no effect here**, because a request cannot carry a
    /// limit. Set it on the client, with `ClientBuilder::max_body_bytes`.
    ///
    /// With a key that cannot be a header value, each call fails with
    /// [`AiError::Configuration`].
    ///
    /// ```
    /// use std::sync::Arc;
    /// use oxbloom_ai::{AiSettings, ChatModel, OpenAiModel};
    /// use oxbloom_config::Config;
    /// use oxbloom_http_client::ClientBuilder;
    ///
    /// let config = Config::from_str("[ai]\nkind = \"openai\"\nmodel = \"m\"")?;
    /// let mut settings = AiSettings::from_config(&config)?;
    /// let client = Arc::new(ClientBuilder::new().build()?);
    /// let model = OpenAiModel::with_client(settings.providers.remove(0), client);
    /// assert_eq!(model.model(), Some("m"));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn with_client(settings: ProviderSettings, client: Arc<dyn HttpClient>) -> Self {
        Self { settings, client }
    }

    /// The request for `chat`, or [`AiError::InvalidRequest`] if no message has any text or
    /// the temperature is not finite, or [`AiError::Configuration`] if the key cannot be sent.
    fn request(&self, chat: &ChatRequest) -> Result<Request, AiError> {
        let mut messages: Vec<Value> = chat
            .messages
            .iter()
            .filter_map(|message| {
                let text = message.text();
                let role = match message.role {
                    Role::User => "user",
                    Role::Assistant => "assistant",
                };
                (!text.is_empty()).then(|| json!({"role": role, "content": text}))
            })
            .collect();
        if messages.is_empty() {
            return Err(AiError::InvalidRequest);
        }
        if let Some(system) = chat.system.as_deref().filter(|system| !system.is_empty()) {
            messages.insert(0, json!({"role": "system", "content": system}));
        }

        let mut body = Map::new();
        let model = chat.model.as_deref().unwrap_or(&self.settings.model);
        body.insert("model".into(), model.into());
        body.insert("messages".into(), messages.into());
        if let Some(value) = chat.temperature {
            body.insert("temperature".into(), Value::Number(temperature(value)?));
        }
        if let Some(max_tokens) = chat.max_tokens.or(self.settings.max_tokens) {
            let field = match self.settings.max_tokens_field {
                MaxTokensField::MaxTokens => "max_tokens",
                MaxTokensField::MaxCompletionTokens => "max_completion_tokens",
            };
            body.insert(field.into(), max_tokens.into());
        }

        let url = format!("{}/chat/completions", self.settings.base_url);
        let mut request = Request::post(url)
            .timeout(self.settings.timeout)
            .body(Body::Json(Value::Object(body)));
        if let Some(key) = api_key(&self.settings)? {
            request = request.header("authorization", &format!("Bearer {key}"));
        }
        Ok(request)
    }

    /// Sends `request` once. `asked` is the model of the reply that names none.
    async fn attempt(&self, request: Request, asked: &str) -> Attempt<ChatResponse> {
        let (error, retry, after) = match self.client.execute(request).await {
            Ok(response) if response.status().is_success() => {
                return Attempt::Done(read_reply(&response, asked));
            }
            Ok(response) => {
                let after = response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(parse_retry_after);
                let (error, retry) = status_error(response.status().as_u16(), after);
                (error, retry, after)
            }
            Err(error) => {
                let (error, retry) = transport_error(&error);
                (error, retry, None)
            }
        };
        if retry {
            Attempt::Retry { error, after }
        } else {
            Attempt::Done(Err(error))
        }
    }
}

#[async_trait]
impl ChatModel for OpenAiModel {
    async fn chat(&self, chat: ChatRequest) -> Result<ChatResponse, AiError> {
        let request = self.request(&chat)?;
        let asked = chat.model.as_deref().unwrap_or(&self.settings.model);
        with_retries(self.settings.max_retries, || {
            self.attempt(request.clone(), asked)
        })
        .await
    }

    fn kind(&self) -> &str {
        "openai"
    }

    fn model(&self) -> Option<&str> {
        Some(&self.settings.model)
    }
}

impl fmt::Debug for OpenAiModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiModel")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Reply {
    model: Option<String>,
    choices: Vec<Choice>,
    usage: Option<ReplyUsage>,
}

#[derive(Deserialize)]
struct Choice {
    message: ReplyMessage,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ReplyMessage {
    content: Option<String>,
    refusal: Option<String>,
}

#[derive(Deserialize)]
struct ReplyUsage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
}

/// The first choice of a successful response.
fn read_reply(response: &Response, asked: &str) -> Result<ChatResponse, AiError> {
    let reply: Reply = serde_json::from_slice(response.bytes()).map_err(|_| AiError::Decode)?;
    let choice = reply.choices.into_iter().next().ok_or(AiError::Decode)?;
    let refused = choice
        .message
        .refusal
        .is_some_and(|refusal| !refusal.is_empty());
    let stop_reason = match choice.finish_reason.as_deref() {
        _ if refused => StopReason::Refusal,
        Some("content_filter") => StopReason::Refusal,
        Some("stop") => StopReason::End,
        Some("length") => StopReason::MaxTokens,
        Some("tool_calls") => StopReason::ToolUse,
        _ => StopReason::Other,
    };
    let content = choice
        .message
        .content
        .filter(|text| !text.is_empty())
        .map(ContentPart::Text)
        .into_iter()
        .collect();
    let usage = reply.usage.map_or_else(Usage::default, |usage| {
        Usage::new(
            usage.prompt_tokens.unwrap_or(0),
            usage.completion_tokens.unwrap_or(0),
        )
    });
    let model = reply
        .model
        .filter(|model| !model.is_empty())
        .unwrap_or_else(|| asked.to_owned());
    Ok(ChatResponse::new(
        Message::new(Role::Assistant, content),
        stop_reason,
        usage,
        model,
    ))
}
