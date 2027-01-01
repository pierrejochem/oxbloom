//! The Anthropic adapter: what goes over the wire and how replies and failures map.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt as _;
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use oxbloom_ai::{
    AiError, AiSettings, AnthropicModel, ChatEvent, ChatModel, ChatRequest, ChatResponse,
    ChatStream, ContentPart, Message, ProviderSettings, Role, Schema, StopReason, ToolCall,
    ToolResult, ToolSpec, Usage,
};
use oxbloom_config::{Config, Secret};
use oxbloom_http_client::{
    Body, ByteStream, HttpClient, HttpClientError, Request, Response, StreamingResponse,
};
use serde_json::{Value, json};

const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

/// A message of the API with these content blocks.
fn reply(content: Value, stop_reason: &str) -> String {
    json!({
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "model": "served",
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 4},
    })
    .to_string()
}

fn hello() -> Result<Response, HttpClientError> {
    response(
        200,
        &reply(json!([{"type": "text", "text": "Hello"}]), "end_turn"),
    )
}

fn own(value: Value) -> ContentPart {
    ContentPart::Provider {
        kind: "anthropic".into(),
        value,
    }
}

/// Answers with the scripted results, in order, and keeps the requests.
#[derive(Default)]
struct Scripted {
    results: Mutex<VecDeque<Result<Response, HttpClientError>>>,
    requests: Mutex<Vec<Request>>,
}

impl Scripted {
    fn new(results: Vec<Result<Response, HttpClientError>>) -> Arc<Self> {
        Arc::new(Self {
            results: Mutex::new(results.into()),
            requests: Mutex::default(),
        })
    }

    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// The JSON body of the request with this index.
    fn body(&self, index: usize) -> Value {
        match self.requests.lock().unwrap()[index].body_ref() {
            Body::Bytes(bytes) => serde_json::from_slice(bytes).expect("a JSON body"),
            _ => panic!("the body is not bytes"),
        }
    }

    /// The value of a header of the request with this index.
    fn header(&self, index: usize, name: &str) -> Option<HeaderValue> {
        let requests = self.requests.lock().unwrap();
        requests[index].headers().get(name).cloned()
    }
}

#[async_trait]
impl HttpClient for Scripted {
    async fn execute(&self, request: Request) -> Result<Response, HttpClientError> {
        self.requests.lock().unwrap().push(request);
        self.results
            .lock()
            .unwrap()
            .pop_front()
            .expect("one result per attempt")
    }
}

fn response(status: u16, body: &str) -> Result<Response, HttpClientError> {
    Ok(Response::new(
        StatusCode::from_u16(status).unwrap(),
        HeaderMap::new(),
        body.as_bytes().to_vec(),
    ))
}

fn settings(lines: &str) -> ProviderSettings {
    let toml =
        format!("[ai]\nkind = \"anthropic\"\nmodel = \"configured\"\napi-key = \"sk-1\"\n{lines}");
    let config = Config::from_str(&toml).expect("valid TOML");
    let mut settings = AiSettings::from_config(&config).expect("valid settings");
    settings.providers.remove(0)
}

fn model(lines: &str, client: &Arc<Scripted>) -> AnthropicModel {
    AnthropicModel::with_client(settings(lines), client.clone())
}

/// The reply to "Hi", with `lines` added to the settings.
async fn chat(lines: &str, client: &Arc<Scripted>) -> Result<ChatResponse, AiError> {
    model(lines, client).chat(ChatRequest::user("Hi")).await
}

#[tokio::test]
async fn sends_key_model_limit_and_fallbacks() {
    let client = Scripted::new(vec![hello()]);
    let model = model(
        "base-url = \"https://gateway.example/x\"\ntimeout = \"7s\"",
        &client,
    );
    assert_eq!(
        (model.kind(), model.model()),
        ("anthropic", Some("configured"))
    );
    model.chat(ChatRequest::user("Hi")).await.unwrap();

    // The whole body: no `thinking`, no `temperature` and no `output_config`.
    assert_eq!(
        client.body(0),
        json!({
            "model": "configured",
            "max_tokens": 16000,
            "messages": [{"role": "user", "content": [{"type": "text", "text": "Hi"}]}],
            "fallbacks": "default",
        })
    );
    // The SDK sends an API key as a bearer token, and one credential only.
    let key = client.header(0, "authorization").unwrap();
    assert_eq!(key, HeaderValue::from_static("Bearer sk-1"));
    assert!(key.is_sensitive());
    assert_eq!(client.header(0, "x-api-key"), None);
    assert_eq!(client.header(0, "anthropic-beta").unwrap(), FALLBACK_BETA);
    assert_eq!(
        client.header(0, "content-type").unwrap(),
        "application/json"
    );
    assert!(client.header(0, "anthropic-version").is_some());
    let requests = client.requests.lock().unwrap();
    assert_eq!(requests[0].method(), Method::POST);
    assert_eq!(requests[0].url(), "https://gateway.example/x/v1/messages");
    assert_eq!(requests[0].timeout_value(), Some(Duration::from_secs(7)));
}

#[tokio::test]
async fn refusal_fallback_off_sends_neither() {
    let client = Scripted::new(vec![hello()]);
    chat("refusal-fallback = false", &client).await.unwrap();
    assert!(client.body(0).get("fallbacks").is_none());
    assert_eq!(client.header(0, "anthropic-beta"), None);
}

/// The API accepts a `fallback` block only with the beta, also when no fallback is asked for.
#[tokio::test]
async fn an_echoed_fallback_block_brings_the_beta_without_fallbacks() {
    let client = Scripted::new(vec![hello()]);
    let request = ChatRequest::user("Hi").message(Message::new(
        Role::Assistant,
        vec![own(fallback()), ContentPart::Text("Yes".into())],
    ));
    model("refusal-fallback = false", &client)
        .chat(request)
        .await
        .unwrap();
    assert!(client.body(0).get("fallbacks").is_none());
    assert_eq!(client.header(0, "anthropic-beta").unwrap(), FALLBACK_BETA);
}

#[tokio::test]
async fn base_url_with_trailing_slash_has_no_double_slash() {
    let client = Scripted::new(vec![hello()]);
    chat("base-url = \"http://localhost:8080/v1/\"", &client)
        .await
        .unwrap();
    let requests = client.requests.lock().unwrap();
    assert_eq!(requests[0].url(), "http://localhost:8080/v1/v1/messages");
}

#[tokio::test]
async fn maps_text_stop_reason_usage_and_model() {
    let client = Scripted::new(vec![hello()]);
    let reply = chat("", &client).await.unwrap();
    assert_eq!(reply.message, Message::assistant("Hello"));
    assert_eq!(reply.stop_reason, StopReason::End);
    assert_eq!(reply.usage, Usage::new(3, 4));
    assert_eq!(reply.model, "served");
}

/// The top-level counts are those of the attempt that answered.
#[tokio::test]
async fn usage_counts_every_attempt_of_a_fallback() {
    let mut body: Value = serde_json::from_str(&reply(json!([fallback()]), "end_turn")).unwrap();
    let attempt = |kind: &str, input: u32, output: u32| {
        json!({
            "type": kind, "model": "m", "input_tokens": input, "output_tokens": output,
            "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0,
            "cache_creation": null,
        })
    };
    for (iterations, usage) in [
        (
            json!([attempt("message", 5, 1), attempt("fallback_message", 3, 4)]),
            Usage::new(8, 5),
        ),
        (json!([attempt("message", 3, 4)]), Usage::new(3, 4)),
        // An entry without counts adds nothing, and without any counts the top-level ones stay.
        (
            json!([{"type": "later"}, attempt("fallback_message", 3, 4)]),
            Usage::new(3, 4),
        ),
        (json!([{"type": "later"}]), Usage::new(3, 4)),
        (json!([]), Usage::new(3, 4)),
        (Value::Null, Usage::new(3, 4)),
    ] {
        body["usage"]["iterations"] = iterations;
        let client = Scripted::new(vec![response(200, &body.to_string())]);
        assert_eq!(chat("", &client).await.unwrap().usage, usage, "{body}");
    }
}

#[tokio::test]
async fn maps_max_tokens_and_tool_use_stop_reasons() {
    for (wire, stop_reason) in [
        ("max_tokens", StopReason::MaxTokens),
        ("tool_use", StopReason::ToolUse),
        ("stop_sequence", StopReason::StopSequence),
        ("pause_turn", StopReason::Other),
        ("something_new", StopReason::Other),
    ] {
        let body = reply(json!([{"type": "text", "text": "Hello"}]), wire);
        let client = Scripted::new(vec![response(200, &body)]);
        let reply = chat("", &client).await.unwrap();
        assert_eq!(reply.stop_reason, stop_reason, "{wire}");
    }
}

#[tokio::test]
async fn a_refusal_with_empty_content_is_ok() {
    let client = Scripted::new(vec![response(200, &reply(json!([]), "refusal"))]);
    let reply = chat("", &client).await.unwrap();
    assert_eq!(reply.stop_reason, StopReason::Refusal);
    assert_eq!(reply.message, Message::new(Role::Assistant, Vec::new()));
}

#[tokio::test]
async fn a_thinking_block_round_trips_unchanged() {
    let content = json!([
        {"type": "thinking", "thinking": "", "signature": "c2ln+/=", "later_field": {"a": [1.5, null]}},
        {"type": "redacted_thinking", "data": "b3BhcXVl"},
        {"type": "text", "text": "Hello"},
    ]);
    let client = Scripted::new(vec![
        response(200, &reply(content.clone(), "end_turn")),
        hello(),
    ]);
    let model = model("", &client);
    let first = model.chat(ChatRequest::user("Hi")).await.unwrap();
    assert_eq!(first.text(), "Hello");
    assert_eq!(first.message.content.len(), 3);
    let next = ChatRequest::user("Hi")
        .message(first.into())
        .message(Message::user("Go on"));
    model.chat(next).await.unwrap();
    let sent = &client.body(1)["messages"][1];
    assert_eq!(sent, &json!({"role": "assistant", "content": content}));
}

fn thinking(text: &str) -> Value {
    json!({"type": "thinking", "thinking": text, "signature": "sig"})
}

fn fallback() -> Value {
    json!({
        "type": "fallback",
        "from": {"model": "a"},
        "to": {"model": "b"},
        "trigger": {"type": "refusal", "category": "cyber"},
    })
}

#[tokio::test]
async fn thinking_before_a_fallback_block_is_not_echoed() {
    let client = Scripted::new(vec![hello()]);
    let request = ChatRequest::user("Hi").message(Message::new(
        Role::Assistant,
        vec![
            own(thinking("first")),
            ContentPart::Text("Half".into()),
            own(fallback()),
            own(json!({"type": "redacted_thinking", "data": "second"})),
            own(fallback()),
            own(thinking("third")),
            ContentPart::Text("Done".into()),
        ],
    ));
    model("", &client).chat(request).await.unwrap();
    assert_eq!(
        client.body(0)["messages"][1]["content"],
        json!([
            {"type": "text", "text": "Half"},
            fallback(),
            fallback(),
            thinking("third"),
            {"type": "text", "text": "Done"},
        ])
    );
}

fn limited(retry_after: &'static str) -> Result<Response, HttpClientError> {
    let mut headers = HeaderMap::new();
    headers.insert("retry-after", HeaderValue::from_static(retry_after));
    Ok(Response::new(
        StatusCode::TOO_MANY_REQUESTS,
        headers,
        Vec::new(),
    ))
}

#[tokio::test(start_paused = true)]
async fn retries_connect_429_503_and_nothing_else() {
    let client = Scripted::new(vec![
        Err(HttpClientError::Connect),
        response(429, ""),
        hello(),
    ]);
    chat("", &client).await.unwrap();
    assert_eq!(client.calls(), 3);

    let client = Scripted::new((0..3).map(|_| response(503, "")).collect());
    assert_eq!(chat("", &client).await, Err(AiError::Unavailable));
    assert_eq!(client.calls(), 3);

    let client = Scripted::new(vec![limited("3"), limited("3"), limited("3")]);
    let start = tokio::time::Instant::now();
    let retry_after = Some(Duration::from_secs(3));
    let result = chat("", &client).await;
    assert_eq!(result, Err(AiError::RateLimited { retry_after }));
    assert_eq!(client.calls(), 3);
    assert!(start.elapsed() >= Duration::from_secs(6));

    // A number too large for a duration asks for a long wait as well.
    for (value, retry_after) in [
        ("3600", Duration::from_secs(3600)),
        ("99999999999999999999999999999999999", Duration::MAX),
    ] {
        let client = Scripted::new(vec![limited(value)]);
        let retry_after = Some(retry_after);
        let result = chat("", &client).await;
        assert_eq!(result, Err(AiError::RateLimited { retry_after }));
        assert_eq!(client.calls(), 1);
    }

    for (result, error) in [
        (Err(HttpClientError::Timeout), AiError::Timeout),
        (Err(HttpClientError::Network), AiError::Unavailable),
        (Err(HttpClientError::TooLarge), AiError::ResponseTooLarge),
        (response(500, ""), AiError::Unavailable),
        (response(529, ""), AiError::Unavailable),
        (response(400, ""), AiError::InvalidRequest),
        (response(401, ""), AiError::Authentication),
        (response(307, ""), AiError::InvalidRequest),
    ] {
        let client = Scripted::new(vec![result]);
        assert_eq!(chat("", &client).await, Err(error));
        assert_eq!(client.calls(), 1);
    }
}

/// Zero is not a wait that the server asks for.
#[tokio::test(start_paused = true)]
async fn a_retry_after_of_zero_is_no_wait_but_still_retried() {
    let client = Scripted::new(vec![limited("0"), limited("0")]);
    let result = chat("max-retries = 1", &client).await;
    assert_eq!(result, Err(AiError::RateLimited { retry_after: None }));
    assert_eq!(client.calls(), 2);
}

/// Never answers.
struct Stuck;

#[async_trait]
impl HttpClient for Stuck {
    async fn execute(&self, _: Request) -> Result<Response, HttpClientError> {
        std::future::pending().await
    }
}

#[tokio::test(start_paused = true)]
async fn a_client_that_never_answers_is_a_timeout_after_one_attempt() {
    let model = AnthropicModel::with_client(settings("timeout = \"5s\""), Arc::new(Stuck));
    let start = tokio::time::Instant::now();
    let result = model.chat(ChatRequest::user("Hi")).await;
    assert_eq!(result, Err(AiError::Timeout));
    assert!(start.elapsed() < Duration::from_secs(6));
}

#[tokio::test]
async fn sends_system_temperature_effort_and_overrides() {
    let client = Scripted::new(vec![hello()]);
    let request = ChatRequest::user("Hi")
        .system("Be brief.")
        .model("asked")
        .max_tokens(50_000)
        .temperature(0.7);
    model("effort = \"xhigh\"\nrefusal-fallback = false", &client)
        .chat(request)
        .await
        .unwrap();
    assert_eq!(
        client.body(0),
        json!({
            "model": "asked",
            "max_tokens": 50000,
            "messages": [{"role": "user", "content": [{"type": "text", "text": "Hi"}]}],
            "system": "Be brief.",
            "temperature": 0.7,
            "output_config": {"effort": "xhigh"},
        })
    );

    let client = Scripted::new(Vec::new());
    let request = ChatRequest::user("Hi").temperature(f32::NAN);
    let result = model("", &client).chat(request).await;
    assert_eq!(result, Err(AiError::InvalidRequest));
}

#[tokio::test]
async fn drops_foreign_parts_and_empty_messages() {
    let client = Scripted::new(vec![response(200, &reply(json!([]), "refusal")), hello()]);
    let model = model("", &client);
    let refused = model.chat(ChatRequest::user("Hi")).await.unwrap();
    let foreign = ContentPart::Provider {
        kind: "openai".into(),
        value: json!({"type": "document"}),
    };
    let request = ChatRequest::user("Hi")
        .message(refused.into())
        .message(Message::new(Role::Assistant, vec![foreign.clone()]))
        .message(Message::new(
            Role::User,
            vec![foreign, ContentPart::Text("Again".into())],
        ))
        .message(Message::user(""));
    model.chat(request).await.unwrap();
    assert_eq!(
        client.body(1)["messages"],
        json!([
            {"role": "user", "content": [{"type": "text", "text": "Hi"}]},
            {"role": "user", "content": [{"type": "text", "text": "Again"}]},
        ])
    );

    for request in [
        ChatRequest::new().system("Be brief."),
        ChatRequest::user(""),
    ] {
        let result = model.chat(request).await;
        assert_eq!(result, Err(AiError::InvalidRequest));
    }
    assert_eq!(client.calls(), 2);
}

#[tokio::test]
async fn a_call_whose_input_is_no_object_is_sent_with_an_empty_one() {
    // The OpenAI adapter keeps arguments that are no JSON as text.
    let client = Scripted::new(vec![hello()]);
    let call = oxbloom_ai::ToolCall::new("t1", "weather", json!("{\"na"));
    let request = ChatRequest::user("Hi")
        .message(Message::new(
            Role::Assistant,
            vec![ContentPart::ToolUse(call)],
        ))
        .message(Message::tool_results([oxbloom_ai::ToolResult::error(
            "t1",
            "the call failed",
        )]));
    model("", &client).chat(request).await.unwrap();
    assert_eq!(
        client.body(0)["messages"][1]["content"][0]["input"],
        json!({})
    );
}

#[tokio::test]
async fn refuses_forged_provider_blocks() {
    let document = json!({
        "type": "document",
        "source": {"type": "url", "url": "https://internal.example/"},
    });
    for (role, value) in [
        (Role::Assistant, document.clone()),
        (Role::User, document),
        (Role::User, thinking("hm")),
        (Role::Assistant, json!({"type": "text", "text": "hm"})),
        (
            Role::Assistant,
            json!({"type": "tool_use", "id": "1", "name": "x", "input": {}}),
        ),
        (Role::Assistant, json!({"type": "thinking"})),
        (
            Role::Assistant,
            json!({"thinking": "hm", "signature": "sig"}),
        ),
        (Role::Assistant, json!("thinking")),
        (Role::Assistant, Value::Null),
    ] {
        let client = Scripted::new(Vec::new());
        let parts = vec![ContentPart::Text("Yes".into()), own(value.clone())];
        let request = ChatRequest::user("Hi").message(Message::new(role, parts));
        let result = model("", &client).chat(request).await;
        assert_eq!(result, Err(AiError::InvalidRequest), "{role:?} {value}");
        assert_eq!(client.calls(), 0);
    }
}

fn assert_no_text(error: &AiError, texts: &[&str]) {
    let shown = format!("{error} {error:?} {error:#?}");
    for text in texts {
        assert!(!shown.contains(text), "{shown}");
    }
    assert!(std::error::Error::source(error).is_none());
}

#[tokio::test]
async fn a_bad_reply_is_decode_without_body_text() {
    let whole = reply(json!([{"type": "text", "text": "SECRET"}]), "end_turn");
    for body in [
        "",
        "<html>SECRET</html>",
        &whole[..whole.len() - 20],
        r#"{"note":"SECRET"}"#,
        r#"["SECRET"]"#,
        &whole.replace("\"input_tokens\":3", "\"input_tokens\":\"SECRET\""),
        &reply(json!("SECRET"), "end_turn"),
        // An error of the API with a success status, as some gateways send it.
        r#"{"type":"error","error":{"type":"api_error","message":"SECRET"}}"#,
    ] {
        let client = Scripted::new(vec![response(200, body)]);
        let error = chat("", &client).await.unwrap_err();
        assert_eq!(error, AiError::Decode, "{body}");
        assert_no_text(&error, &["SECRET"]);
        assert_eq!(client.calls(), 1);
    }
}

#[tokio::test]
async fn errors_hold_neither_key_nor_body() {
    for status in [400, 401, 403, 404, 413, 429, 500, 503] {
        let body = json!({
            "type": "error",
            "error": {"type": "invalid_request_error", "message": "PROMPT sk-1"},
        });
        let client = Scripted::new(vec![response(status, &body.to_string())]);
        let error = model("max-retries = 0", &client)
            .chat(ChatRequest::user("PROMPT"))
            .await
            .unwrap_err();
        assert_no_text(&error, &["PROMPT", "sk-1"]);
    }
    let model = model("", &Scripted::new(Vec::new()));
    let shown = format!("{model:?} {model:#?}");
    assert!(!shown.contains("sk-1") && !shown.contains("configured"));
}

#[tokio::test]
async fn settings_with_no_or_a_bad_key_or_a_bad_url_are_a_configuration_error() {
    let mut without_key = settings("");
    without_key.api_key = None;
    let mut bad_url = settings("");
    bad_url.base_url = "not a url".into();
    // `AiSettings` refuses such a key, but the field is public.
    let mut bad_key = settings("");
    bad_key.api_key = Some(Secret::new("sk-SECRET\n".to_owned()));
    let mut foreign_key = settings("");
    foreign_key.api_key = Some(Secret::new("sk-SECRET\u{e9}".to_owned()));
    for settings in [without_key, bad_url, bad_key, foreign_key] {
        let client = Scripted::new(Vec::new());
        let model = AnthropicModel::with_client(settings.clone(), client);
        let result = model.chat(ChatRequest::user("Hi")).await;
        assert_eq!(result, Err(AiError::Configuration));
        let error = AnthropicModel::new(settings, None).unwrap_err();
        assert_eq!(error, AiError::Configuration);
        assert_no_text(&error, &["SECRET"]);
    }
}

/// Answers every connection with `reply` after it has read the whole request.
fn server(reply: String) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut data = Vec::new();
            let mut buffer = [0u8; 1024];
            loop {
                let read = stream.read(&mut buffer).unwrap_or(0);
                data.extend_from_slice(&buffer[..read]);
                let text = String::from_utf8_lossy(&data);
                let complete = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    head.lines()
                        .filter_map(|line| line.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, length)| length.trim().parse::<usize>().ok())
                        .is_some_and(|length| body.len() >= length)
                });
                if read == 0 || complete {
                    break;
                }
            }
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    address
}

fn ok_reply() -> String {
    let reply = reply(json!([{"type": "text", "text": "Hello"}]), "end_turn");
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    )
}

async fn chat_with_new(lines: &str) -> Result<String, AiError> {
    let model = AnthropicModel::new(settings(lines), None)?;
    let reply = model.chat(ChatRequest::user("Hi")).await?;
    Ok(reply.text())
}

const CHILD: &str = "OXBLOOM_AI_ANTHROPIC_CHILD";

/// Runs the test `name` again in a child process with these variables set, so the environment
/// of the running process is never changed.
fn run_child(name: &str, variables: &[(&str, &str)]) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, "1");
    // `REQUEST_METHOD` makes reqwest ignore `HTTP_PROXY`, as for a CGI program.
    for name in ["NO_PROXY", "no_proxy", "REQUEST_METHOD"] {
        command.env_remove(name);
    }
    command.envs(variables.iter().copied());
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

/// The SDK can read a key, a token, a base URL and headers from the environment.
#[test]
fn only_the_settings_are_used_and_no_variable_of_the_sdk() {
    if std::env::var_os(CHILD).is_some() {
        let client = Scripted::new(vec![hello()]);
        block_on(chat("", &client)).unwrap();
        let requests = client.requests.lock().unwrap();
        assert_eq!(requests[0].url(), "https://api.anthropic.com/v1/messages");
        let headers = requests[0].headers();
        assert_eq!(headers["authorization"], "Bearer sk-1");
        for (name, value) in headers {
            let value = value.to_str().unwrap();
            assert!(!value.contains("from-env"), "{name}: {value}");
        }
        return;
    }
    run_child(
        "only_the_settings_are_used_and_no_variable_of_the_sdk",
        &[
            ("ANTHROPIC_API_KEY", "key-from-env"),
            ("ANTHROPIC_AUTH_TOKEN", "token-from-env"),
            ("ANTHROPIC_BASE_URL", "https://from-env.example"),
            (
                "ANTHROPIC_CUSTOM_HEADERS",
                "x-api-key: from-env\nx-other: from-env",
            ),
        ],
    );
}

/// Neither an `http` nor an `https` loopback provider may connect to the proxy.
#[test]
fn built_with_new_reaches_a_loopback_server() {
    if std::env::var_os(CHILD).is_some() {
        block_on(async {
            let address = server(ok_reply());
            let base = format!("timeout = \"5s\"\nbase-url = \"http://{address}\"");
            assert_eq!(chat_with_new(&base).await, Ok("Hello".to_owned()));
            // Nothing listens on this port: a direct call cannot connect.
            let dead = TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap();
            let base = format!("timeout = \"5s\"\nmax-retries = 0\nbase-url = \"https://{dead}\"");
            assert_eq!(chat_with_new(&base).await, Err(AiError::Unavailable));
        });
        return;
    }
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    let url = format!("http://{}", proxy.local_addr().unwrap());
    let variables = [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .map(|name| (name, url.as_str()));
    run_child("built_with_new_reaches_a_loopback_server", &variables);
    assert_eq!(
        proxy.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "a loopback provider connected to the proxy"
    );
}

#[tokio::test]
async fn built_with_new_follows_no_redirect_and_limits_the_reply() {
    let target = server(ok_reply());
    let redirect = server(format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{target}/\r\n\
         Content-Length: 0\r\nConnection: close\r\n\r\n"
    ));
    let base = format!("base-url = \"http://{redirect}\"");
    assert_eq!(chat_with_new(&base).await, Err(AiError::InvalidRequest));

    let base = format!("base-url = \"http://{target}\"\nmax-response-bytes = 10");
    assert_eq!(chat_with_new(&base).await, Err(AiError::ResponseTooLarge));
}

/// Calls the real provider. Run it by hand with `OXBLOOM_LIVE_ANTHROPIC_MODEL` and
/// `OXBLOOM_LIVE_ANTHROPIC_API_KEY`, and if needed `OXBLOOM_LIVE_ANTHROPIC_BASE_URL`, set:
/// `cargo test -p oxbloom-ai --features anthropic --test anthropic -- --ignored`.
#[tokio::test]
#[ignore = "calls a real provider"]
async fn live_anthropic_chat() {
    let var = |name: &str| std::env::var(format!("OXBLOOM_LIVE_ANTHROPIC_{name}")).ok();
    let model = var("MODEL").expect("OXBLOOM_LIVE_ANTHROPIC_MODEL");
    let key = var("API_KEY").expect("OXBLOOM_LIVE_ANTHROPIC_API_KEY");
    let mut toml = format!("[ai]\nkind = \"anthropic\"\nmodel = {model:?}\napi-key = {key:?}\n");
    if let Some(base_url) = var("BASE_URL") {
        toml.push_str(&format!("base-url = {base_url:?}\n"));
    }
    let config = Config::from_str(&toml).expect("valid TOML");
    let mut settings = AiSettings::from_config(&config).expect("valid settings");
    let model = AnthropicModel::new(settings.providers.remove(0), None).expect("a client");
    let question = ChatRequest::user("Answer with the word: pong").max_tokens(2_000);
    let reply = model.chat(question.clone()).await.expect("a reply");
    assert!(!reply.text().is_empty());
    // The reply goes back with its thinking blocks.
    let next = question
        .message(reply.into())
        .message(Message::user("Once more"));
    let reply = model.chat(next).await.expect("a second reply");
    assert!(!reply.text().is_empty());
}

// Streaming.

/// One scripted streaming reply.
struct Opened {
    status: u16,
    content_type: &'static str,
    chunks: Vec<Result<String, HttpClientError>>,
    /// After the chunks, stay open and send nothing.
    hangs: bool,
}

/// Answers `execute_stream` with the scripted replies, in order, and keeps the requests.
#[derive(Default)]
struct Streaming {
    results: Mutex<VecDeque<Result<Opened, HttpClientError>>>,
    requests: Mutex<Vec<Request>>,
}

#[async_trait]
impl HttpClient for Streaming {
    async fn execute(&self, _request: Request) -> Result<Response, HttpClientError> {
        panic!("a stream must not be buffered");
    }

    async fn execute_stream(&self, request: Request) -> Result<StreamingResponse, HttpClientError> {
        self.requests.lock().unwrap().push(request);
        let opened = self
            .results
            .lock()
            .unwrap()
            .pop_front()
            .expect("one result per attempt")?;
        let mut headers = HeaderMap::new();
        headers.insert(
            "content-type",
            HeaderValue::from_static(opened.content_type),
        );
        let chunks = opened
            .chunks
            .into_iter()
            .map(|chunk| chunk.map(bytes::Bytes::from));
        let chunks = futures_util::stream::iter(chunks);
        let body: ByteStream = if opened.hangs {
            Box::pin(chunks.chain(futures_util::stream::pending()))
        } else {
            Box::pin(chunks)
        };
        let status = StatusCode::from_u16(opened.status).unwrap();
        Ok(StreamingResponse::new(status, headers, body))
    }
}

fn streaming(results: Vec<Result<Opened, HttpClientError>>) -> Arc<Streaming> {
    Arc::new(Streaming {
        results: Mutex::new(results.into()),
        requests: Mutex::default(),
    })
}

fn opened(status: u16, content_type: &'static str, body: &str) -> Result<Opened, HttpClientError> {
    Ok(Opened {
        status,
        content_type,
        chunks: vec![Ok(body.to_owned())],
        hangs: false,
    })
}

fn sse(events: &[Value]) -> Result<Opened, HttpClientError> {
    Ok(Opened {
        status: 200,
        content_type: "text/event-stream; charset=utf-8",
        chunks: events.iter().map(|event| Ok(frame(event))).collect(),
        hangs: false,
    })
}

fn frame(event: &Value) -> String {
    let kind = event["type"].as_str().expect("an event type");
    format!("event: {kind}\ndata: {event}\n\n")
}

/// The events of the API for a message with these blocks, `message_stop` last.
fn message_events(content: &[Value], stop_reason: &str) -> Vec<Value> {
    let mut start: Value = serde_json::from_str(&reply(json!([]), "end_turn")).unwrap();
    start["stop_reason"] = Value::Null;
    start["usage"]["output_tokens"] = json!(1);
    let mut events = vec![json!({"type": "message_start", "message": start})];
    for (index, block) in content.iter().enumerate() {
        let mut open = block.clone();
        let mut deltas = Vec::new();
        match block["type"].as_str() {
            Some("text") => {
                open["text"] = json!("");
                let text = block["text"].as_str().unwrap();
                let (first, rest) = text.split_at(text.len().min(3));
                for piece in [first, rest] {
                    deltas.push(json!({"type": "text_delta", "text": piece}));
                }
            }
            Some("thinking") => {
                open["thinking"] = json!("");
                open["signature"] = json!("");
                deltas.push(json!({"type": "thinking_delta", "thinking": block["thinking"]}));
                deltas.push(json!({"type": "signature_delta", "signature": block["signature"]}));
            }
            Some("tool_use") => {
                open["input"] = json!({});
                // A string stands for the raw text of arguments that may not be whole.
                let arguments = match block["input"].as_str() {
                    Some(raw) => raw.to_owned(),
                    None => block["input"].to_string(),
                };
                let (first, rest) = arguments.split_at(arguments.len().min(3));
                for piece in [first, rest] {
                    deltas.push(json!({"type": "input_json_delta", "partial_json": piece}));
                }
            }
            _ => {}
        }
        events.push(json!({"type": "content_block_start", "index": index, "content_block": open}));
        for delta in deltas {
            events.push(json!({"type": "content_block_delta", "index": index, "delta": delta}));
        }
        events.push(json!({"type": "content_block_stop", "index": index}));
    }
    events.push(json!({
        "type": "message_delta",
        "delta": {"stop_reason": stop_reason, "stop_sequence": null},
        "usage": {"output_tokens": 4},
    }));
    events.push(json!({"type": "message_stop"}));
    events
}

fn hello_events() -> Vec<Value> {
    message_events(&[json!({"type": "text", "text": "Hello"})], "end_turn")
}

async fn open_stream(lines: &str, client: &Arc<Streaming>) -> Result<ChatStream, AiError> {
    let model = AnthropicModel::with_client(settings(lines), client.clone());
    model.stream(ChatRequest::user("Hi")).await
}

async fn stream_events(lines: &str, client: &Arc<Streaming>) -> Vec<Result<ChatEvent, AiError>> {
    let mut stream = open_stream(lines, client).await.expect("stream");
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event);
    }
    events
}

fn end(events: &[Result<ChatEvent, AiError>]) -> &ChatResponse {
    match events.last() {
        Some(Ok(ChatEvent::End(response))) => response,
        other => panic!("no end: {other:?}"),
    }
}

fn text(piece: &str) -> Result<ChatEvent, AiError> {
    Ok(ChatEvent::Text(piece.to_owned()))
}

#[tokio::test]
async fn text_pieces_then_parts_then_end() {
    let content = [thinking("hm"), json!({"type": "text", "text": "Hello"})];
    let client = streaming(vec![sse(&message_events(&content, "end_turn"))]);
    let events = stream_events("", &client).await;
    assert_eq!(events.len(), 4, "{events:?}");
    assert_eq!(events[..2], [text("Hel"), text("lo")]);
    assert_eq!(events[2], Ok(ChatEvent::Part(own(thinking("hm")))));
    assert_eq!(end(&events).message.text(), "Hello");

    let requests = client.requests.lock().unwrap();
    let Body::Bytes(bytes) = requests[0].body_ref() else {
        panic!("the body is not bytes");
    };
    let body: Value = serde_json::from_slice(bytes).unwrap();
    assert_eq!(body["stream"], json!(true));
    assert_eq!(
        requests[0].idle_timeout_value(),
        Some(Duration::from_secs(60))
    );
}

#[tokio::test]
async fn end_equals_what_chat_returns_for_the_same_message() {
    let content = [thinking("hm"), json!({"type": "text", "text": "Hello"})];
    let client = Scripted::new(vec![response(200, &reply(json!(content), "max_tokens"))]);
    let whole = chat("", &client).await.unwrap();

    let client = streaming(vec![sse(&message_events(&content, "max_tokens"))]);
    let events = stream_events("", &client).await;
    assert_eq!(end(&events), &whole);
    assert_eq!(whole.usage, Usage::new(3, 4));
}

#[tokio::test]
async fn a_fallback_block_mid_stream_stays_in_end() {
    let content = [fallback(), json!({"type": "text", "text": "Hello"})];
    let client = streaming(vec![sse(&message_events(&content, "end_turn"))]);
    let events = stream_events("", &client).await;
    let response = end(&events);
    assert!(
        matches!(&response.message.content[0], ContentPart::Provider { value, .. } if value["type"] == "fallback"),
        "{response:?}"
    );
}

#[tokio::test]
async fn a_missing_message_stop_is_unavailable() {
    let mut events = hello_events();
    events.pop();
    let client = streaming(vec![sse(&events)]);
    let events = stream_events("", &client).await;
    assert_eq!(events, [text("Hel"), text("lo"), Err(AiError::Unavailable)]);
}

#[tokio::test]
async fn an_error_event_is_unavailable_and_shows_no_text() {
    let mut events = hello_events();
    events.truncate(3);
    events.push(json!({
        "type": "error",
        "error": {"type": "overloaded_error", "message": "SECRET"},
    }));
    let client = streaming(vec![sse(&events)]);
    let events = stream_events("", &client).await;
    assert_eq!(events, [text("Hel"), Err(AiError::Unavailable)]);
}

/// A gateway may hold the response open after the last event.
#[tokio::test(start_paused = true)]
async fn message_stop_ends_the_answer_while_the_body_stays_open() {
    let mut reply = sse(&hello_events()).unwrap();
    reply.hangs = true;
    let client = streaming(vec![Ok(reply)]);
    let started = tokio::time::Instant::now();
    let events = stream_events("stream-idle-timeout = \"30s\"", &client).await;
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(end(&events).message.text(), "Hello");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn silence_is_a_timeout() {
    let mut events = hello_events();
    events.truncate(3);
    let mut reply = sse(&events).unwrap();
    reply.hangs = true;
    let client = streaming(vec![Ok(reply)]);
    let events = stream_events("stream-idle-timeout = \"5s\"", &client).await;
    assert_eq!(events, [text("Hel"), Err(AiError::Timeout)]);
}

#[tokio::test]
async fn an_oversize_stream_is_too_large() {
    let client = streaming(vec![sse(&hello_events())]);
    let events = stream_events("max-response-bytes = 300", &client).await;
    assert_eq!(events.last(), Some(&Err(AiError::ResponseTooLarge)));
}

#[tokio::test]
async fn a_failed_read_maps_like_the_client() {
    for (failure, error) in [
        (HttpClientError::Connect, AiError::Unavailable),
        (HttpClientError::Timeout, AiError::Timeout),
        (HttpClientError::TooLarge, AiError::ResponseTooLarge),
    ] {
        let mut events = hello_events();
        events.truncate(3);
        let mut reply = sse(&events).unwrap();
        reply.chunks.push(Err(failure));
        let client = streaming(vec![Ok(reply)]);
        let events = stream_events("", &client).await;
        assert_eq!(events, [text("Hel"), Err(error)]);
        assert_eq!(client.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_529_or_html_200_while_opening_fails_like_chat() {
    let error = r#"{"type":"error","error":{"type":"overloaded_error","message":"SECRET"}}"#;
    for (status, content_type, body, expected) in [
        (529, "application/json", error, AiError::Unavailable),
        (400, "application/json", error, AiError::InvalidRequest),
        (200, "text/html", "<html>SECRET</html>", AiError::Decode),
    ] {
        let client = streaming(vec![opened(status, content_type, body)]);
        let result = open_stream("", &client).await;
        assert_eq!(result.err(), Some(expected), "{status}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_429_while_opening_is_retried() {
    let client = streaming(vec![
        opened(429, "application/json", "{}"),
        Err(HttpClientError::Connect),
        sse(&hello_events()),
    ]);
    end(&stream_events("", &client).await);
    assert_eq!(client.requests.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_client_without_streaming_is_unsupported() {
    let client = Scripted::new(Vec::new());
    let result = model("", &client).stream(ChatRequest::user("Hi")).await;
    assert_eq!(result.err(), Some(AiError::Unsupported));
    assert_eq!(client.calls(), 0);
}

/// The same for a stream; run like [`live_anthropic_chat`].
#[tokio::test]
#[ignore = "calls a real provider"]
async fn live_stream_anthropic() {
    let var = |name: &str| std::env::var(format!("OXBLOOM_LIVE_ANTHROPIC_{name}")).ok();
    let model = var("MODEL").expect("OXBLOOM_LIVE_ANTHROPIC_MODEL");
    let key = var("API_KEY").expect("OXBLOOM_LIVE_ANTHROPIC_API_KEY");
    let mut toml = format!("[ai]\nkind = \"anthropic\"\nmodel = {model:?}\napi-key = {key:?}\n");
    if let Some(base_url) = var("BASE_URL") {
        toml.push_str(&format!("base-url = {base_url:?}\n"));
    }
    let config = Config::from_str(&toml).expect("valid TOML");
    let mut settings = AiSettings::from_config(&config).expect("valid settings");
    let model = AnthropicModel::new(settings.providers.remove(0), None).expect("a client");
    let request = ChatRequest::user("Count from 1 to 20.").max_tokens(2_000);
    let mut stream = model.stream(request).await.expect("a stream");
    let mut pieces = 0;
    while let Some(event) = stream.next().await {
        match event.expect("an event") {
            ChatEvent::Text(_) => pieces += 1,
            ChatEvent::End(reply) => assert!(!reply.text().is_empty()),
            _ => {}
        }
    }
    assert!(pieces > 1, "{pieces}");
}

#[derive(oxbloom_ai::Schema)]
#[allow(dead_code)]
struct City {
    name: String,
}

fn tool_use(id: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": "weather", "input": input})
}

fn call(id: &str, city: &str) -> ContentPart {
    ContentPart::ToolUse(ToolCall::new(id, "weather", json!({"name": city})))
}

#[tokio::test]
async fn sends_tools_and_the_output_schema_next_to_the_effort() {
    let client = Scripted::new(vec![hello()]);
    let request = ChatRequest::user("Hi")
        .tool(ToolSpec::new::<City>("weather", "The weather"))
        .output::<City>();
    model("effort = \"low\"", &client)
        .chat(request)
        .await
        .unwrap();

    let body = client.body(0);
    assert_eq!(
        body["tools"],
        json!([{"name": "weather", "description": "The weather", "input_schema": City::schema()}])
    );
    assert_eq!(
        body["output_config"],
        json!({"effort": "low", "format": {"type": "json_schema", "schema": City::schema()}})
    );

    let client = Scripted::new(vec![hello()]);
    let request = ChatRequest::user("Hi").output::<City>();
    model("", &client).chat(request).await.unwrap();
    assert_eq!(client.body(0).get("tools"), None);
    assert_eq!(
        client.body(0)["output_config"]["format"]["type"],
        "json_schema"
    );
}

#[tokio::test]
async fn sends_thinking_calls_and_results_back_in_order() {
    let client = Scripted::new(vec![hello()]);
    let calls = vec![own(thinking("hm")), call("t1", "Bonn"), call("t2", "Kiel")];
    let results = vec![
        ContentPart::Text("And?".into()),
        ContentPart::ToolResult(ToolResult::new("t1", "rain")),
        ContentPart::ToolResult(ToolResult::error("t2", "no such city")),
    ];
    let request = ChatRequest::user("Hi")
        .message(Message::new(Role::Assistant, calls))
        .message(Message::new(Role::User, results));
    model("", &client).chat(request).await.unwrap();

    let messages = client.body(0)["messages"].clone();
    assert_eq!(
        messages[1]["content"],
        json!([
            thinking("hm"),
            tool_use("t1", json!({"name": "Bonn"})),
            tool_use("t2", json!({"name": "Kiel"})),
        ])
    );
    // The API wants the results before any text of the message.
    assert_eq!(
        messages[2]["content"],
        json!([
            {"type": "tool_result", "tool_use_id": "t1", "content": "rain"},
            {"type": "tool_result", "tool_use_id": "t2", "content": "no such city",
             "is_error": true},
            {"type": "text", "text": "And?"},
        ])
    );
}

#[tokio::test]
async fn a_tool_use_or_document_block_as_a_provider_part_is_refused() {
    for block in [
        tool_use("t1", json!({})),
        json!({"type": "document", "source": {"type": "url", "url": "https://example.com/a"}}),
    ] {
        let client = Scripted::new(Vec::new());
        let request =
            ChatRequest::user("Hi").message(Message::new(Role::Assistant, vec![own(block)]));
        let result = model("", &client).chat(request).await;
        assert_eq!(result, Err(AiError::InvalidRequest));
    }
}

#[tokio::test]
async fn reads_a_tool_use_in_its_place() {
    let content = json!([
        thinking("hm"),
        tool_use("t1", json!({"name": "Bonn"})),
        {"type": "text", "text": "Done"},
    ]);
    let client = Scripted::new(vec![response(200, &reply(content, "tool_use"))]);
    let response = chat("", &client).await.unwrap();
    assert_eq!(response.stop_reason, StopReason::ToolUse);
    assert_eq!(
        response.message.content,
        [
            own(thinking("hm")),
            call("t1", "Bonn"),
            ContentPart::Text("Done".into())
        ]
    );
}

#[tokio::test]
async fn the_token_limit_leaves_out_the_last_call() {
    let content = json!([
        tool_use("t1", json!({"name": "Bonn"})),
        tool_use("t2", json!({})),
    ]);
    let client = Scripted::new(vec![response(200, &reply(content, "max_tokens"))]);
    let response = chat("", &client).await.unwrap();
    assert_eq!(response.stop_reason, StopReason::MaxTokens);
    assert_eq!(response.message.content, [call("t1", "Bonn")]);
}

#[tokio::test]
async fn a_streamed_call_is_one_part() {
    let content = [
        json!({"type": "text", "text": "Hello"}),
        tool_use("t1", json!({"name": "Bonn"})),
    ];
    let client = streaming(vec![sse(&message_events(&content, "tool_use"))]);
    let events = stream_events("", &client).await;
    assert_eq!(events.len(), 4, "{events:?}");
    assert_eq!(events[2], Ok(ChatEvent::Part(call("t1", "Bonn"))));
    assert_eq!(end(&events).stop_reason, StopReason::ToolUse);
    assert_eq!(end(&events).tool_calls().count(), 1);
}

#[tokio::test]
async fn a_stream_cut_off_in_the_arguments_ends_without_the_call() {
    let content = [
        json!({"type": "text", "text": "Hello"}),
        tool_use("t1", json!("{\"na")),
    ];
    let client = streaming(vec![sse(&message_events(&content, "max_tokens"))]);
    let events = stream_events("", &client).await;
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(end(&events).stop_reason, StopReason::MaxTokens);
    assert_eq!(end(&events).message, Message::assistant("Hello"));
}
