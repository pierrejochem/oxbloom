//! The calls whose logs `anthropic_logs.rs` and `anthropic_log_bridge.rs` inspect.

use std::collections::VecDeque;
use std::fmt::Debug;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt as _;
use http::{HeaderMap, StatusCode};
use oxbloom_ai::{
    AiError, AiModels, AiSettings, AnthropicModel, ChatEvent, ChatRequest, ContentPart, Message,
    NamedChatModel, Role, Schema, ToolCall, ToolResult, ToolSpec,
};
use oxbloom_config::Config;
use oxbloom_http_client::{HttpClient, HttpClientError, Request, Response, StreamingResponse};
use serde_json::{Value, json};

pub const PROMPT: &str = "PROMPT-MARKER";
pub const REPLY: &str = "REPLY-MARKER";
pub const PATH: &str = "PATH-MARKER";
pub const HOST: &str = "host-marker.example";
pub const KEY: &str = "KEY-MARKER";
/// In the descriptions, arguments and results of tools.
pub const TOOL: &str = "TOOL-MARKER";
/// The SDK warns about this deprecated model.
pub const MODEL: &str = "claude-opus-4-5";

#[derive(Schema)]
#[allow(dead_code)]
struct Lookup {
    /// TOOL-MARKER
    query: String,
}

/// A request that offers a tool and sends an earlier call and its result.
fn request() -> ChatRequest {
    let call = ToolCall::new("t0", "lookup", json!({"query": TOOL}));
    ChatRequest::user(PROMPT)
        .system(PROMPT)
        .tool(ToolSpec::new::<Lookup>("lookup", TOOL))
        .message(Message::new(
            Role::Assistant,
            vec![ContentPart::ToolUse(call)],
        ))
        .message(Message::tool_results([ToolResult::new("t0", TOOL)]))
}

/// Fails with every line that comes from the SDK or has a marker.
pub fn assert_no_leak<T: Debug>(lines: &[T], target: impl Fn(&T) -> &str) {
    let leaks: Vec<_> = lines
        .iter()
        .filter(|line| {
            let text = format!("{line:?}");
            target(line).starts_with("anthropic")
                || [PROMPT, REPLY, PATH, HOST, KEY, TOOL]
                    .iter()
                    .any(|marker| text.contains(marker))
        })
        .collect();
    assert!(leaks.is_empty(), "{leaks:#?}");
}

/// Answers with the scripted results, in order. Logs an event in a span of its own, after the
/// future was polled a second time.
struct Scripted(Mutex<VecDeque<Result<Response, HttpClientError>>>);

#[async_trait]
impl HttpClient for Scripted {
    async fn execute(&self, _: Request) -> Result<Response, HttpClientError> {
        tokio::task::yield_now().await;
        tracing::info_span!(target: "client", "client.request")
            .in_scope(|| tracing::info!(target: "client", "client event"));
        let result = self.0.lock().unwrap().pop_front();
        result.expect("one result per attempt")
    }
}

/// Logs like [`Scripted`], also while its body is read.
struct Streams(Vec<Result<&'static str, HttpClientError>>);

#[async_trait]
impl HttpClient for Streams {
    async fn execute(&self, _: Request) -> Result<Response, HttpClientError> {
        unreachable!("a stream must not be buffered")
    }

    async fn execute_stream(&self, _: Request) -> Result<StreamingResponse, HttpClientError> {
        tracing::info_span!(target: "client", "client.request")
            .in_scope(|| tracing::info!(target: "client", "client event"));
        let chunks: Vec<_> = self
            .0
            .iter()
            .map(|chunk| match chunk {
                Ok(text) => Ok(bytes::Bytes::from_static(text.as_bytes())),
                Err(_) => Err(HttpClientError::Connect),
            })
            .collect();
        let body = futures_util::stream::iter(chunks).then(async |chunk| {
            tokio::task::yield_now().await;
            tracing::info!(target: "client", "client chunk");
            chunk
        });
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "text/event-stream".parse().unwrap());
        Ok(StreamingResponse::new(
            StatusCode::OK,
            headers,
            Box::pin(body),
        ))
    }
}

/// The parts of a streamed reply with the marker in it. The message has a constant that is null,
/// which the SDK logs while the stream is polled.
const START: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":null,\"role\":\"assistant\",\"model\":\"claude-opus-4-5\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":3,\"output_tokens\":1}}}\n\n";
const PIECE: &str = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"REPLY-MARKER\"}}\n\n";
const REST: &str = "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"lookup\",\"input\":{}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"query\\\":\\\"TOOL-MARKER\\\"}\"}}\n\nevent: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":4}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
const ERROR: &str = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"PROMPT-MARKER\"}}\n\n";

/// The events of a stream from these chunks, at most `limit` of them; then it is dropped.
async fn stream(
    chunks: Vec<Result<&'static str, HttpClientError>>,
    limit: usize,
) -> Vec<Result<ChatEvent, AiError>> {
    let settings = settings(&format!("https://{HOST}/{PATH}"));
    let model = AnthropicModel::with_client(settings, Arc::new(Streams(chunks)));
    let models = AiModels::new(vec![NamedChatModel::new("a", Arc::new(model))]).unwrap();
    let request = request();
    let mut stream = models.get("a").unwrap().stream(request).await.unwrap();
    let mut events = Vec::new();
    while events.len() < limit
        && let Some(event) = stream.next().await
    {
        events.push(event);
    }
    events
}

/// A whole stream, one with an error in it, and one that is dropped half-read: three calls of
/// the client.
pub async fn every_stream() {
    let events = stream(vec![Ok(START), Ok(PIECE), Ok(REST)], 9).await;
    assert!(
        matches!(events.last(), Some(Ok(ChatEvent::End(end))) if end.tool_calls().count() == 1),
        "{events:?}"
    );
    let events = stream(vec![Ok(START), Ok(PIECE), Ok(ERROR)], 9).await;
    assert_eq!(events.last(), Some(&Err(AiError::Unavailable)));
    let events = stream(vec![Ok(START), Ok(PIECE), Ok(REST)], 1).await;
    assert_eq!(events, [Ok(ChatEvent::Text(REPLY.to_owned()))]);
}

/// Logs who drops the call when its future is dropped.
struct Stuck(&'static str);

impl Drop for Stuck {
    fn drop(&mut self) {
        tracing::info!(target: "client", dropped_by = self.0, "client future dropped");
    }
}

/// Logs like [`Scripted`] and never answers. The text names who drops its future.
struct NeverAnswers(&'static str);

#[async_trait]
impl HttpClient for NeverAnswers {
    async fn execute(&self, _: Request) -> Result<Response, HttpClientError> {
        let _stuck = Stuck(self.0);
        tokio::task::yield_now().await;
        tracing::info_span!(target: "client", "client.request")
            .in_scope(|| tracing::info!(target: "client", "client event"));
        std::future::pending().await
    }
}

fn response(status: u16, body: &str) -> Result<Response, HttpClientError> {
    Ok(Response::new(
        StatusCode::from_u16(status).unwrap(),
        HeaderMap::new(),
        body.as_bytes().to_vec(),
    ))
}

/// A reply of the API.
pub fn message() -> Value {
    json!({
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "model": MODEL,
        "content": [
            {"type": "text", "text": REPLY},
            {"type": "tool_use", "id": "t1", "name": "lookup", "input": {"query": TOOL}},
        ],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 4},
    })
}

pub fn ok() -> Result<Response, HttpClientError> {
    response(200, &message().to_string())
}

fn settings(base_url: &str) -> oxbloom_ai::ProviderSettings {
    let toml = format!(
        "[ai]\nkind = \"anthropic\"\nmodel = \"{MODEL}\"\napi-key = \"{KEY}\"\n\
         base-url = \"{base_url}\"\nmax-retries = 1\n"
    );
    let config = Config::from_str(&toml).expect("valid TOML");
    let mut settings = AiSettings::from_config(&config).expect("valid settings");
    settings.providers.remove(0)
}

/// The text of the reply to a prompt with the marker, through [`AiModels`].
async fn ask(model: AnthropicModel) -> Result<String, AiError> {
    let models = AiModels::new(vec![NamedChatModel::new("a", Arc::new(model))]).unwrap();
    let request = request();
    let reply = models.get("a").unwrap().chat(request).await?;
    Ok(reply.text())
}

/// The outcome of a call that gets these results, one per attempt.
pub async fn chat(results: Vec<Result<Response, HttpClientError>>) -> Result<String, AiError> {
    let client = Arc::new(Scripted(Mutex::new(results.into())));
    let settings = settings(&format!("https://{HOST}/{PATH}"));
    ask(AnthropicModel::with_client(settings, client)).await
}

/// One call per kind of outcome, the last one through the real HTTP client. The client gets 11
/// requests. It does not finish two of them: the SDK drops one, the caller the other.
pub async fn every_outcome() {
    let reply = Ok(REPLY.to_owned());
    assert_eq!(chat(vec![ok()]).await, reply);

    let error = json!({
        "type": "error",
        "error": {"type": "invalid_request_error", "message": format!("{MODEL}: {PROMPT}")},
    });
    let refused = response(400, &error.to_string());
    assert_eq!(chat(vec![refused]).await, Err(AiError::InvalidRequest));

    let limited = response(429, &error.to_string());
    assert_eq!(chat(vec![limited, ok()]).await, reply);

    let cut = response(200, &format!("{{\"content\": \"{REPLY}"));
    assert_eq!(chat(vec![cut]).await, Err(AiError::Decode));

    // The SDK accepts a constant that is null, and logs that.
    let mut odd = message();
    odd["type"] = Value::Null;
    assert_eq!(chat(vec![response(200, &odd.to_string())]).await, reply);

    // The SDK refuses an optional field of the wrong type.
    let mut odd = message();
    odd["stop_sequence"] = json!({REPLY: REPLY});
    let odd = response(200, &odd.to_string());
    assert_eq!(chat(vec![odd]).await, Err(AiError::Decode));

    let failed = || Err(HttpClientError::Connect);
    let result = chat(vec![failed(), failed()]).await;
    assert_eq!(result, Err(AiError::Unavailable));

    let stuck = |dropped_by, timeout| {
        let mut settings = settings(&format!("https://{HOST}/{PATH}"));
        settings.timeout = timeout;
        ask(AnthropicModel::with_client(
            settings,
            Arc::new(NeverAnswers(dropped_by)),
        ))
    };
    let result = stuck("sdk", Duration::from_millis(50)).await;
    assert_eq!(result, Err(AiError::Timeout));
    let call = stuck("caller", Duration::from_secs(600));
    let result = tokio::time::timeout(Duration::from_millis(50), call).await;
    assert!(result.is_err(), "the caller gave up");

    let settings = settings(&format!("http://{}/{PATH}", server()));
    assert_eq!(
        ask(AnthropicModel::new(settings, None).unwrap()).await,
        reply
    );
}

/// A server that answers one request.
fn server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut buffer = [0; 4096];
        // The JSON body is sent in one piece and ends with a brace.
        while !request.ends_with(b"}") {
            let read = stream.read(&mut buffer).unwrap();
            assert_ne!(read, 0, "the request ended early");
            request.extend_from_slice(&buffer[..read]);
        }
        let body = message().to_string();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    address
}
