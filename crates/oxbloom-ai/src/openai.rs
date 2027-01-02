//! The adapter for the OpenAI-compatible chat protocol, `POST {base-url}/chat/completions`.
//!
//! No `serde_json::Error` and no body leaves this module: both can quote the reply.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::future::poll_fn;
use std::mem;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream;
use http::{HeaderMap, StatusCode};
use oxbloom_http_client::{
    Body, ByteStream, HttpClient, HttpClientError, Request, Response, StreamingResponse,
};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value, json};

use crate::http::{api_key, provider_client, temperature, transport_error};
use crate::retry::{Attempt, parse_retry_after, status_error, with_retries};
use crate::sse::SseParser;
use crate::{
    AiError, ChatEvent, ChatModel, ChatRequest, ChatResponse, ChatStream, ContentPart,
    MaxTokensField, Message, ProviderSettings, Role, StopReason, ToolCall, ToolSpec, Usage,
};

/// A model behind the OpenAI-compatible chat protocol, of OpenAI or of any server that speaks
/// it. The `Debug` output shows no configured text.
///
/// [`stream`](ChatModel::stream) asks for server-sent events; `timeout` then limits the wait
/// for the response headers, `stream-idle-timeout` each wait for more data, and
/// `max-response-bytes` the whole stream. Only opening the stream is retried.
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
    /// **For `chat`, `max_response_bytes` of `settings` has no effect here**, because a request
    /// cannot carry a limit. Set it on the client, with `ClientBuilder::max_body_bytes`. A stream
    /// counts its bytes itself, so there it applies.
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

    /// The request for `chat`, or [`AiError::InvalidRequest`] if no message has anything to
    /// send, the request fails [`ChatRequest::check`] or the temperature is not finite, or [`AiError::Configuration`] if the key cannot be sent.
    fn request(&self, chat: &ChatRequest, stream: bool) -> Result<Request, AiError> {
        chat.check()?;
        let mut messages: Vec<Value> = Vec::with_capacity(chat.messages.len());
        for message in &chat.messages {
            push_message(&mut messages, message);
        }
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
        if !chat.tools.is_empty() {
            let tools: Vec<Value> = chat.tools.iter().map(tool).collect();
            body.insert("tools".into(), tools.into());
        }
        if let Some(schema) = &chat.output {
            body.insert(
                "response_format".into(),
                json!({
                    "type": "json_schema",
                    "json_schema": {"name": "output", "strict": true, "schema": schema},
                }),
            );
        }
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

        if stream {
            body.insert("stream".into(), true.into());
            body.insert("stream_options".into(), json!({"include_usage": true}));
        }

        let url = format!("{}/chat/completions", self.settings.base_url);
        let mut request = Request::post(url)
            .timeout(self.settings.timeout)
            .body(Body::Json(Value::Object(body)));
        if let Some(key) = api_key(&self.settings)? {
            request = request.header("authorization", &format!("Bearer {key}"));
        }
        if stream {
            request = request.idle_timeout(self.settings.stream_idle_timeout);
        }
        Ok(request)
    }

    /// Sends `request` once. `asked` is the model of the reply that names none.
    async fn attempt(&self, request: Request, asked: &str) -> Attempt<ChatResponse> {
        match self.client.execute(request).await {
            Ok(response) if response.status().is_success() => {
                Attempt::Done(read_reply(&response, asked))
            }
            Ok(response) => refused(response.status(), response.headers()),
            Err(error) => failed(&error),
        }
    }

    /// Sends `request` once and returns as soon as the reply has started.
    async fn open(&self, request: Request) -> Attempt<StreamingResponse> {
        match self.client.execute_stream(request).await {
            Ok(response) if response.status().is_success() => Attempt::Done(Ok(response)),
            Ok(response) => refused(response.status(), response.headers()),
            Err(error) => failed(&error),
        }
    }
}

/// Adds what `message` holds: the calls of an assistant with its text, and the results of a user
/// before its text, because they have to follow the calls directly.
fn push_message(messages: &mut Vec<Value>, message: &Message) {
    let text = message.text();
    let role = match message.role {
        Role::User => "user",
        Role::Assistant => "assistant",
    };
    let mut calls = Vec::new();
    for part in &message.content {
        match part {
            ContentPart::ToolUse(call) => calls.push(json!({
                "id": call.id,
                "type": "function",
                "function": {"name": call.name, "arguments": call.sent_input().to_string()},
            })),
            ContentPart::ToolResult(result) => messages.push(json!({
                "role": "tool",
                "tool_call_id": result.id,
                "content": result.content,
            })),
            _ => {}
        }
    }
    if !calls.is_empty() {
        let text = (!text.is_empty()).then_some(text);
        messages.push(json!({"role": role, "content": text, "tool_calls": calls}));
    } else if !text.is_empty() {
        messages.push(json!({"role": role, "content": text}));
    }
}

fn tool(tool: &ToolSpec) -> Value {
    json!({"type": "function", "function": {
        "name": tool.name,
        "description": tool.description,
        "parameters": tool.input_schema,
    }})
}

/// The attempt that got a status that is not a success.
pub(crate) fn refused<T>(status: StatusCode, headers: &HeaderMap) -> Attempt<T> {
    let after = headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(parse_retry_after);
    let (error, retry) = status_error(status.as_u16(), after);
    attempt_again(error, retry, after)
}

/// The attempt that got no response.
pub(crate) fn failed<T>(error: &HttpClientError) -> Attempt<T> {
    let (error, retry) = transport_error(error);
    attempt_again(error, retry, None)
}

fn attempt_again<T>(error: AiError, retry: bool, after: Option<Duration>) -> Attempt<T> {
    if retry {
        Attempt::Retry { error, after }
    } else {
        Attempt::Done(Err(error))
    }
}

#[async_trait]
impl ChatModel for OpenAiModel {
    async fn chat(&self, chat: ChatRequest) -> Result<ChatResponse, AiError> {
        let request = self.request(&chat, false)?;
        let asked = chat.model.as_deref().unwrap_or(&self.settings.model);
        with_retries(self.settings.max_retries, || {
            self.attempt(request.clone(), asked)
        })
        .await
    }

    async fn stream(&self, chat: ChatRequest) -> Result<ChatStream, AiError> {
        let request = self.request(&chat, true)?;
        let response =
            with_retries(self.settings.max_retries, || self.open(request.clone())).await?;
        // A proxy page, or a server that ignores `stream`, must not pass for an answer.
        let is_events = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"));
        if !is_events {
            return Err(AiError::Decode);
        }
        let asked = chat.model.unwrap_or_else(|| self.settings.model.clone());
        let reader = Reader::new(
            response.into_body(),
            self.settings.max_response_bytes,
            asked,
        );
        Ok(ChatStream::new(stream::unfold(reader, Reader::next)))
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
    tool_calls: Option<Vec<ReplyCall>>,
}

#[derive(Deserialize)]
struct ReplyCall {
    /// Which call a streamed fragment belongs to.
    index: Option<u64>,
    id: Option<String>,
    function: Option<ReplyFunction>,
}

#[derive(Deserialize)]
struct ReplyFunction {
    name: Option<String>,
    arguments: Option<String>,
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
    let refused = is_refusal(choice.message.refusal.as_deref());
    let mut stop_reason = stop_reason(choice.finish_reason.as_deref(), refused);
    let mut content: Vec<ContentPart> = choice
        .message
        .content
        .filter(|text| !text.is_empty())
        .map(ContentPart::Text)
        .into_iter()
        .collect();
    let calls = choice.message.tool_calls.unwrap_or_default();
    let count = calls.len();
    for (at, call) in calls.into_iter().enumerate() {
        let (name, arguments) = match call.function {
            Some(function) => (function.name, function.arguments),
            None => (None, None),
        };
        // At the token limit the last call may be only half there.
        let cut_off = stop_reason == StopReason::MaxTokens && at + 1 == count;
        if let Some(call) = tool_call(call.id, name, arguments, cut_off)? {
            content.push(ContentPart::ToolUse(call));
        }
    }
    stop_reason = with_calls(stop_reason, &content);
    let usage = reply.usage.map_or_else(Usage::default, usage);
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

/// The call the provider wrote. A call that was `cut_off` and is not whole is `None`.
fn tool_call(
    id: Option<String>,
    name: Option<String>,
    arguments: Option<String>,
    cut_off: bool,
) -> Result<Option<ToolCall>, AiError> {
    let id = id.filter(|id| !id.is_empty());
    let name = name.filter(|name| !name.is_empty());
    let input = match arguments.filter(|arguments| !arguments.is_empty()) {
        // Text that is no JSON stays as a string: no tool takes it, and the model can be told.
        Some(arguments) => match serde_json::from_str(&arguments) {
            Ok(value) => Some(value),
            Err(_) => (!cut_off).then_some(Value::String(arguments)),
        },
        // A tool without arguments; but nothing of them may have arrived yet.
        None => (!cut_off).then(|| Value::Object(Map::new())),
    };
    match (id, name, input) {
        (Some(id), Some(name), Some(input)) => Ok(Some(ToolCall::new(id, name, input))),
        _ if cut_off => Ok(None),
        _ => Err(AiError::Decode),
    }
}

/// A reply that holds a call asks for it, whatever the server calls the end.
fn with_calls(stop_reason: StopReason, content: &[ContentPart]) -> StopReason {
    let has_call = content
        .iter()
        .any(|part| matches!(part, ContentPart::ToolUse(_)));
    match stop_reason {
        StopReason::End | StopReason::Other if has_call => StopReason::ToolUse,
        other => other,
    }
}

fn is_refusal(refusal: Option<&str>) -> bool {
    refusal.is_some_and(|refusal| !refusal.is_empty())
}

fn stop_reason(finish_reason: Option<&str>, refused: bool) -> StopReason {
    match finish_reason {
        _ if refused => StopReason::Refusal,
        Some("content_filter") => StopReason::Refusal,
        Some("stop") => StopReason::End,
        Some("length") => StopReason::MaxTokens,
        Some("tool_calls") => StopReason::ToolUse,
        _ => StopReason::Other,
    }
}

fn usage(usage: ReplyUsage) -> Usage {
    Usage::new(
        usage.prompt_tokens.unwrap_or(0),
        usage.completion_tokens.unwrap_or(0),
    )
}

/// One event of a streamed reply.
#[derive(Deserialize)]
struct Chunk {
    model: Option<String>,
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    usage: Option<ReplyUsage>,
    /// Set instead of the rest when the provider fails while it writes.
    error: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct ChunkChoice {
    delta: Option<ReplyMessage>,
    finish_reason: Option<String>,
}

/// Reads the events of a reply and keeps what the final answer needs.
struct Reader {
    /// `None` once the reply is over.
    body: Option<ByteStream>,
    parser: SseParser,
    /// The data of the events that are read but not handled.
    events: VecDeque<String>,
    /// What is left of `max-response-bytes`; it bounds the parser and the text as well.
    left: usize,
    asked: String,
    model: Option<String>,
    text: String,
    refused: bool,
    finish_reason: Option<String>,
    usage: Usage,
    /// The tool calls as far as they have arrived, by index and then in the order in which the
    /// calls of one index started.
    calls: BTreeMap<(u64, usize), Partial>,
    /// What is left to give once the reply is over.
    last: VecDeque<Result<ChatEvent, AiError>>,
}

/// A tool call that is still arriving.
#[derive(Default)]
struct Partial {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

impl Reader {
    fn new(body: ByteStream, max_bytes: usize, asked: String) -> Self {
        Self {
            body: Some(body),
            parser: SseParser::default(),
            events: VecDeque::new(),
            left: max_bytes,
            asked,
            model: None,
            text: String::new(),
            refused: false,
            finish_reason: None,
            usage: Usage::default(),
            calls: BTreeMap::new(),
            last: VecDeque::new(),
        }
    }

    /// The next event of the answer, for [`stream::unfold`].
    async fn next(mut self) -> Option<(Result<ChatEvent, AiError>, Self)> {
        loop {
            while let Some(data) = self.events.pop_front() {
                if data == "[DONE]" {
                    self.finish();
                    break;
                }
                match self.read(&data) {
                    Ok(Some(piece)) => return Some((Ok(ChatEvent::Text(piece)), self)),
                    Ok(None) => {}
                    Err(error) => return Some((Err(error), self)),
                }
            }
            if let Some(event) = self.last.pop_front() {
                return Some((event, self));
            }
            let body = self.body.as_mut()?;
            match poll_fn(|cx| body.as_mut().poll_next(cx)).await {
                Some(Ok(bytes)) => {
                    let Some(left) = self.left.checked_sub(bytes.len()) else {
                        return Some((Err(AiError::ResponseTooLarge), self));
                    };
                    self.left = left;
                    self.events.extend(self.parser.push(&bytes));
                }
                Some(Err(error)) => {
                    let (error, _) = transport_error(&error);
                    return Some((Err(error), self));
                }
                None => self.finish(),
            }
        }
    }

    /// Takes over one event, and returns the piece of text it brought.
    fn read(&mut self, data: &str) -> Result<Option<String>, AiError> {
        let chunk: Chunk = serde_json::from_str(data).map_err(|_| AiError::Decode)?;
        if chunk.error.is_some() {
            return Err(AiError::Unavailable);
        }
        if let Some(model) = chunk.model.filter(|model| !model.is_empty()) {
            self.model = Some(model);
        }
        if let Some(reported) = chunk.usage {
            self.usage = usage(reported);
        }
        let Some(choice) = chunk.choices.into_iter().next() else {
            return Ok(None);
        };
        if choice.finish_reason.is_some() {
            self.finish_reason = choice.finish_reason;
        }
        let Some(delta) = choice.delta else {
            return Ok(None);
        };
        self.refused |= is_refusal(delta.refusal.as_deref());
        for call in delta.tool_calls.unwrap_or_default() {
            self.collect(call);
        }
        let piece = delta.content.filter(|piece| !piece.is_empty());
        if let Some(piece) = &piece {
            self.text.push_str(piece);
        }
        Ok(piece)
    }

    /// Adds one fragment to its call. A fragment with an id of its own starts a new call, also
    /// when the server gives no index or repeats one.
    fn collect(&mut self, call: ReplyCall) {
        let id = call.id.filter(|id| !id.is_empty());
        let last_index = self.calls.last_key_value().map(|((index, _), _)| *index);
        let index = call.index.or(last_index).unwrap_or(0);
        let at_index = || self.calls.range((index, 0)..=(index, usize::MAX));
        let same = at_index().find(|(_, partial)| id.is_some() && partial.id == id);
        let key = match (same, at_index().next_back()) {
            (Some((&key, _)), _) => key,
            (None, Some((&(_, nth), last))) if id.is_some() && last.id.is_some() => {
                (index, nth + 1)
            }
            (None, Some((&key, _))) => key,
            (None, None) => (index, 0),
        };
        let partial = self.calls.entry(key).or_default();
        if id.is_some() {
            partial.id = id;
        }
        let Some(function) = call.function else {
            return;
        };
        if let Some(name) = function.name.filter(|name| !name.is_empty()) {
            partial.name = Some(name);
        }
        partial
            .arguments
            .push_str(function.arguments.as_deref().unwrap_or_default());
    }

    /// Ends the reply: `last` gets the calls and the whole answer, or the error.
    fn finish(&mut self) {
        self.body = None;
        self.events.clear();
        match self.end() {
            Ok(response) => {
                let calls = response.message.content.iter();
                let parts = calls.filter(|part| matches!(part, ContentPart::ToolUse(_)));
                self.last
                    .extend(parts.map(|part| Ok(ChatEvent::Part(part.clone()))));
                self.last.push_back(Ok(ChatEvent::End(response)));
            }
            Err(error) => self.last.push_back(Err(error)),
        }
    }

    /// The whole answer, or [`AiError::Unavailable`] if the provider never finished it.
    fn end(&mut self) -> Result<ChatResponse, AiError> {
        let finish_reason = self.finish_reason.as_deref().ok_or(AiError::Unavailable)?;
        let mut stop_reason = stop_reason(Some(finish_reason), self.refused);
        let text = mem::take(&mut self.text);
        let mut content: Vec<ContentPart> = (!text.is_empty())
            .then_some(ContentPart::Text(text))
            .into_iter()
            .collect();
        let calls = mem::take(&mut self.calls);
        let count = calls.len();
        for (at, call) in calls.into_values().enumerate() {
            let cut_off = stop_reason == StopReason::MaxTokens && at + 1 == count;
            let arguments = Some(call.arguments);
            if let Some(call) = tool_call(call.id, call.name, arguments, cut_off)? {
                content.push(ContentPart::ToolUse(call));
            }
        }
        stop_reason = with_calls(stop_reason, &content);
        let model = self
            .model
            .take()
            .unwrap_or_else(|| mem::take(&mut self.asked));
        Ok(ChatResponse::new(
            Message::new(Role::Assistant, content),
            stop_reason,
            self.usage,
            model,
        ))
    }
}
