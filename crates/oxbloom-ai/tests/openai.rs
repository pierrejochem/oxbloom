//! The OpenAI-compatible adapter: what goes over the wire and how replies and failures map.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use oxbloom_ai::{
    AiError, AiSettings, ChatEvent, ChatModel, ChatRequest, ChatResponse, ContentPart, Message,
    OpenAiModel, ProviderSettings, Role, Schema, StopReason, Tool, ToolCall, ToolLoop, ToolResult,
    ToolSpec, Usage,
};
use oxbloom_config::{Config, Secret};
use oxbloom_http_client::{
    Body, HttpClient, HttpClientError, Request, Response, StreamingResponse,
};
use serde_json::{Value, json};

const REPLY: &str = r#"{"model":"served","choices":[{"message":{"role":"assistant","content":"Hello"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":4}}"#;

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

    /// The JSON body of the only request.
    fn body(&self) -> Value {
        let requests = self.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        match requests[0].body_ref() {
            Body::Json(value) => value.clone(),
            _ => panic!("the body is not JSON"),
        }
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
    let toml = format!("[ai]\nkind = \"openai\"\nmodel = \"configured\"\n{lines}");
    let config = Config::from_str(&toml).expect("valid TOML");
    let mut settings = AiSettings::from_config(&config).expect("valid settings");
    settings.providers.remove(0)
}

fn model(lines: &str, client: &Arc<Scripted>) -> OpenAiModel {
    OpenAiModel::with_client(settings(lines), client.clone())
}

#[tokio::test]
async fn sends_url_body_and_bearer_key() {
    let client = Scripted::new(vec![response(200, REPLY)]);
    let model = model(
        "api-key = \"sk-1\"\nbase-url = \"https://gateway.example/v1/\"\ntimeout = \"7s\"",
        &client,
    );
    assert_eq!(
        (model.kind(), model.model()),
        ("openai", Some("configured"))
    );
    let request = ChatRequest::new()
        .system("Be brief.")
        .message(Message::user("Hi"))
        .message(Message::new(
            Role::Assistant,
            vec![
                ContentPart::Text("Hel".into()),
                ContentPart::Text("lo".into()),
            ],
        ))
        .message(Message::user("Bye"))
        .model("asked")
        .max_tokens(20)
        .temperature(0.5);
    model.chat(request).await.unwrap();

    assert_eq!(
        client.body(),
        json!({
            "model": "asked",
            "messages": [
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": "Hi"},
                {"role": "assistant", "content": "Hello"},
                {"role": "user", "content": "Bye"},
            ],
            "temperature": 0.5,
            // A gateway is not `api.openai.com`, so the limit has the older name.
            "max_tokens": 20,
        })
    );
    let requests = client.requests.lock().unwrap();
    assert_eq!(requests[0].method(), Method::POST);
    assert_eq!(
        requests[0].url(),
        "https://gateway.example/v1/chat/completions"
    );
    assert_eq!(requests[0].timeout_value(), Some(Duration::from_secs(7)));
    let key = &requests[0].headers()["authorization"];
    assert_eq!(key, &HeaderValue::from_static("Bearer sk-1"));
    assert!(key.is_sensitive());
}

#[tokio::test]
async fn sends_no_key_header_and_no_limit_when_unset() {
    let client = Scripted::new(vec![response(200, REPLY)]);
    model("", &client)
        .chat(ChatRequest::user("Hi"))
        .await
        .unwrap();
    assert_eq!(
        client.body(),
        json!({"model": "configured", "messages": [{"role": "user", "content": "Hi"}]})
    );
    let requests = client.requests.lock().unwrap();
    assert!(!requests[0].headers().contains_key("authorization"));
}

#[tokio::test]
async fn uses_the_configured_limit_field() {
    for (lines, field) in [
        ("", "max_completion_tokens"),
        ("max-tokens-field = \"max_tokens\"", "max_tokens"),
        (
            "base-url = \"https://gateway.example/v1\"\n\
             max-tokens-field = \"max_completion_tokens\"",
            "max_completion_tokens",
        ),
    ] {
        let client = Scripted::new(vec![response(200, REPLY)]);
        model(&format!("max-tokens = 9\n{lines}"), &client)
            .chat(ChatRequest::user("Hi"))
            .await
            .unwrap();
        let body = client.body();
        assert_eq!(body[field], json!(9), "{lines}");
        assert_eq!(body.as_object().unwrap().len(), 3, "{body}");
    }
}

#[tokio::test]
async fn maps_finish_reasons_and_usage() {
    async fn chat(body: &str) -> oxbloom_ai::ChatResponse {
        let client = Scripted::new(vec![response(200, body)]);
        model("", &client)
            .chat(ChatRequest::user("Hi"))
            .await
            .unwrap()
    }

    let reply = chat(REPLY).await;
    assert_eq!(reply.message, Message::assistant("Hello"));
    assert_eq!(reply.stop_reason, StopReason::End);
    assert_eq!(reply.usage, Usage::new(3, 4));
    assert_eq!(reply.model, "served");

    for (finish, stop_reason) in [
        ("\"length\"", StopReason::MaxTokens),
        ("\"tool_calls\"", StopReason::ToolUse),
        ("\"content_filter\"", StopReason::Refusal),
        ("\"other\"", StopReason::Other),
        ("null", StopReason::Other),
    ] {
        let body =
            format!(r#"{{"choices":[{{"message":{{"content":null}},"finish_reason":{finish}}}]}}"#);
        let reply = chat(&body).await;
        assert_eq!(reply.stop_reason, stop_reason, "{finish}");
        assert_eq!(reply.message, Message::new(Role::Assistant, Vec::new()));
        // Neither usage nor a model name is in the reply.
        assert_eq!(reply.usage, Usage::default());
        assert_eq!(reply.model, "configured");
    }

    let refused = chat(
        r#"{"choices":[{"message":{"content":null,"refusal":"No."},"finish_reason":"stop"}],"usage":null}"#,
    )
    .await;
    assert_eq!(refused.stop_reason, StopReason::Refusal);
}

#[tokio::test]
async fn drops_foreign_provider_parts_and_empty_messages() {
    let client = Scripted::new(vec![response(200, REPLY)]);
    let foreign = ContentPart::Provider {
        kind: "anthropic".into(),
        value: json!({"type": "thinking", "thinking": "hidden"}),
    };
    let request = ChatRequest::user("Hi")
        .message(Message::new(Role::Assistant, vec![foreign.clone()]))
        .message(Message::new(
            Role::Assistant,
            vec![foreign, ContentPart::Text("Yes".into())],
        ))
        .message(Message::user(""));
    model("", &client).chat(request).await.unwrap();
    assert_eq!(
        client.body()["messages"],
        json!([
            {"role": "user", "content": "Hi"},
            {"role": "assistant", "content": "Yes"},
        ])
    );
}

#[tokio::test]
async fn empty_conversation_is_invalid_and_sends_nothing() {
    for request in [
        ChatRequest::new(),
        ChatRequest::new().system("Be brief."),
        ChatRequest::user(""),
    ] {
        let client = Scripted::new(Vec::new());
        let result = model("", &client).chat(request).await;
        assert_eq!(result, Err(AiError::InvalidRequest));
        assert_eq!(client.calls(), 0);
    }
}

#[tokio::test]
async fn sends_no_system_message_for_an_empty_system_prompt() {
    let client = Scripted::new(vec![response(200, REPLY)]);
    model("", &client)
        .chat(ChatRequest::user("Hi").system(""))
        .await
        .unwrap();
    assert_eq!(
        client.body()["messages"],
        json!([{"role": "user", "content": "Hi"}])
    );
}

#[tokio::test]
async fn non_finite_temperature_is_invalid_and_sends_nothing() {
    for temperature in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let client = Scripted::new(Vec::new());
        let request = ChatRequest::user("Hi").temperature(temperature);
        let result = model("", &client).chat(request).await;
        assert_eq!(result, Err(AiError::InvalidRequest), "{temperature}");
        assert_eq!(client.calls(), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn retries_connect_429_503() {
    let client = Scripted::new(vec![
        Err(HttpClientError::Connect),
        response(429, "slow down"),
        response(200, REPLY),
    ]);
    model("", &client)
        .chat(ChatRequest::user("Hi"))
        .await
        .unwrap();
    assert_eq!(client.calls(), 3);

    let limited = || {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("3"));
        Ok(Response::new(
            StatusCode::TOO_MANY_REQUESTS,
            headers,
            Vec::new(),
        ))
    };
    let client = Scripted::new(vec![limited(), limited(), limited()]);
    let start = tokio::time::Instant::now();
    let result = model("", &client).chat(ChatRequest::user("Hi")).await;
    let retry_after = Some(Duration::from_secs(3));
    assert_eq!(result, Err(AiError::RateLimited { retry_after }));
    assert_eq!(client.calls(), 3);
    assert!(start.elapsed() >= Duration::from_secs(6));

    let client = Scripted::new((0..3).map(|_| response(503, "")).collect());
    let result = model("", &client).chat(ChatRequest::user("Hi")).await;
    assert_eq!(result, Err(AiError::Unavailable));
    assert_eq!(client.calls(), 3);
}

/// A number too large for a duration asks for a long wait as well.
#[tokio::test(start_paused = true)]
async fn an_oversized_retry_after_ends_the_retries() {
    for (value, retry_after) in [
        ("3600", Duration::from_secs(3600)),
        ("99999999999999999999999999999999999", Duration::MAX),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static(value));
        let limited = Response::new(StatusCode::TOO_MANY_REQUESTS, headers, Vec::new());
        let client = Scripted::new(vec![Ok(limited)]);
        let result = model("", &client).chat(ChatRequest::user("Hi")).await;
        let retry_after = Some(retry_after);
        assert_eq!(result, Err(AiError::RateLimited { retry_after }));
        assert_eq!(client.calls(), 1);
    }
}

/// `AiSettings` refuses such a key, but the field is public.
#[tokio::test]
async fn a_key_that_fits_no_header_is_a_configuration_error() {
    for key in ["sk-SECRET\n", "sk-SECRET\u{e9}", " "] {
        let mut settings = settings("");
        settings.api_key = Some(Secret::new(key.to_owned()));
        let error = OpenAiModel::new(settings.clone(), None).unwrap_err();
        assert_eq!(error, AiError::Configuration);
        assert!(!format!("{error} {error:?}").contains("SECRET"));

        let client = Scripted::new(Vec::new());
        let model = OpenAiModel::with_client(settings, client.clone());
        let result = model.chat(ChatRequest::user("Hi")).await;
        assert_eq!(result, Err(AiError::Configuration));
        assert_eq!(client.calls(), 0);
    }
}

#[tokio::test]
async fn sends_the_shortest_decimal_of_the_temperature() {
    for (temperature, wire) in [(0.7, "0.7"), (0.1, "0.1"), (1.0, "1.0"), (0.0, "0.0")] {
        let client = Scripted::new(vec![response(200, REPLY)]);
        let request = ChatRequest::user("Hi").temperature(temperature);
        model("", &client).chat(request).await.unwrap();
        assert_eq!(client.body()["temperature"].to_string(), wire);
    }
}

#[tokio::test(start_paused = true)]
async fn never_retries_timeout_network_500() {
    for (result, error) in [
        (Err(HttpClientError::Timeout), AiError::Timeout),
        (Err(HttpClientError::TooLarge), AiError::ResponseTooLarge),
        (Err(HttpClientError::Network), AiError::Unavailable),
        (response(500, ""), AiError::Unavailable),
        (response(401, ""), AiError::Authentication),
        (response(302, ""), AiError::InvalidRequest),
    ] {
        let client = Scripted::new(vec![result]);
        let found = model("", &client).chat(ChatRequest::user("Hi")).await;
        assert_eq!(found, Err(error));
        assert_eq!(client.calls(), 1);
    }
}

#[tokio::test]
async fn html_truncated_or_choiceless_reply_is_decode_without_body_text() {
    for body in [
        "<html>SECRET</html>",
        r#"{"choices":[{"message":{"content":"SECRET"#,
        r#"{"choices":[],"note":"SECRET"}"#,
        r#"{"note":"SECRET"}"#,
        r#"{"choices":"SECRET"}"#,
        r#"{"choices":[{"finish_reason":"SECRET"}]}"#,
    ] {
        let client = Scripted::new(vec![response(200, body)]);
        let error = model("", &client)
            .chat(ChatRequest::user("Hi"))
            .await
            .unwrap_err();
        assert_eq!(error, AiError::Decode, "{body}");
        assert!(!format!("{error} {error:?}").contains("SECRET"));
        assert!(std::error::Error::source(&error).is_none());
        assert_eq!(client.calls(), 1);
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
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{REPLY}",
        REPLY.len()
    )
}

async fn chat_with_new(lines: &str) -> Result<String, AiError> {
    let model = OpenAiModel::new(settings(lines), None)?;
    let reply = model.chat(ChatRequest::user("Hi")).await?;
    Ok(reply.text())
}

const CHILD: &str = "OXBLOOM_AI_OPENAI_CHILD";

/// The proxy variables are set for a child process of this test binary, so the environment of
/// the running process is never changed. Neither an `http` nor an `https` loopback provider
/// may connect to the proxy.
#[test]
fn built_with_new_reaches_a_loopback_server() {
    const NAME: &str = "built_with_new_reaches_a_loopback_server";
    if std::env::var_os(CHILD).is_some() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let address = server(ok_reply());
                let base = format!("timeout = \"5s\"\nbase-url = \"http://{address}/v1\"");
                assert_eq!(chat_with_new(&base).await, Ok("Hello".to_owned()));
                // Nothing listens on this port: a direct call cannot connect.
                let dead = TcpListener::bind("127.0.0.1:0")
                    .unwrap()
                    .local_addr()
                    .unwrap();
                let base =
                    format!("timeout = \"5s\"\nmax-retries = 0\nbase-url = \"https://{dead}/v1\"");
                assert_eq!(chat_with_new(&base).await, Err(AiError::Unavailable));
            });
        return;
    }
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    let url = format!("http://{}", proxy.local_addr().unwrap());
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", NAME, "--nocapture"])
        .env(CHILD, "1");
    // `REQUEST_METHOD` makes reqwest ignore `HTTP_PROXY`, as for a CGI program.
    for name in ["NO_PROXY", "no_proxy", "REQUEST_METHOD"] {
        command.env_remove(name);
    }
    for name in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        command.env(name, &url);
    }
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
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
    let base = format!("base-url = \"http://{redirect}/v1\"");
    assert_eq!(chat_with_new(&base).await, Err(AiError::InvalidRequest));

    let base = format!("base-url = \"http://{target}/v1\"\nmax-response-bytes = 10");
    assert_eq!(chat_with_new(&base).await, Err(AiError::ResponseTooLarge));
}

/// Calls a real provider. Run it by hand with `OXBLOOM_LIVE_OPENAI_MODEL`, and if needed
/// `OXBLOOM_LIVE_OPENAI_API_KEY` and `OXBLOOM_LIVE_OPENAI_BASE_URL`, set:
/// `cargo test -p oxbloom-ai --features openai,config --test openai -- --ignored`.
#[tokio::test]
#[ignore = "calls a real provider"]
async fn live_openai_chat() {
    let var = |name: &str| std::env::var(format!("OXBLOOM_LIVE_OPENAI_{name}")).ok();
    let model = var("MODEL").expect("OXBLOOM_LIVE_OPENAI_MODEL");
    let mut toml = format!("[ai]\nkind = \"openai\"\nmodel = {model:?}\n");
    for (name, key) in [("API_KEY", "api-key"), ("BASE_URL", "base-url")] {
        if let Some(value) = var(name) {
            toml.push_str(&format!("{key} = {value:?}\n"));
        }
    }
    let config = Config::from_str(&toml).expect("valid TOML");
    let mut settings = AiSettings::from_config(&config).expect("valid settings");
    let model = OpenAiModel::new(settings.providers.remove(0), None).expect("a client");
    let reply = model
        .chat(ChatRequest::user("Answer with the word: pong").max_tokens(2_000))
        .await
        .expect("a reply");
    assert!(!reply.text().is_empty());
}

// Streaming.

type Chunks = Vec<Result<Vec<u8>, HttpClientError>>;

/// The status, content type and body of a reply.
type Opened = Result<(u16, &'static str, Chunks), HttpClientError>;

/// Answers `execute_stream` with the scripted results, in order, and keeps the requests.
#[derive(Default)]
struct Streaming {
    results: Mutex<VecDeque<Opened>>,
    requests: Mutex<Vec<Request>>,
}

#[async_trait]
impl HttpClient for Streaming {
    async fn execute(&self, _request: Request) -> Result<Response, HttpClientError> {
        panic!("a stream must not be buffered");
    }

    async fn execute_stream(&self, request: Request) -> Result<StreamingResponse, HttpClientError> {
        self.requests.lock().unwrap().push(request);
        let (status, content_type, chunks) = self
            .results
            .lock()
            .unwrap()
            .pop_front()
            .expect("one result per attempt")?;
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static(content_type));
        let chunks = chunks
            .into_iter()
            .map(|chunk| chunk.map(bytes::Bytes::from));
        Ok(StreamingResponse::new(
            StatusCode::from_u16(status).unwrap(),
            headers,
            Box::pin(futures_util::stream::iter(chunks)),
        ))
    }
}

fn streaming(results: Vec<Opened>) -> Arc<Streaming> {
    Arc::new(Streaming {
        results: Mutex::new(results.into()),
        requests: Mutex::default(),
    })
}

fn sse(chunks: &[&str]) -> Opened {
    let chunks = chunks.iter().map(|c| Ok(c.as_bytes().to_vec())).collect();
    Ok((200, "text/event-stream; charset=utf-8", chunks))
}

/// One event with a delta and a finish reason, both as JSON.
fn delta(delta: &str, finish: &str) -> String {
    format!(
        "data: {{\"model\":\"served\",\"choices\":[{{\"delta\":{delta},\"finish_reason\":{finish}}}]}}\n\n"
    )
}

const DONE: &str = "data: [DONE]\n\n";

async fn events(client: &Arc<Streaming>, lines: &str) -> Vec<Result<ChatEvent, AiError>> {
    let model = OpenAiModel::with_client(settings(lines), client.clone());
    let mut stream = model.stream(ChatRequest::user("Hi")).await.expect("stream");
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
async fn the_request_asks_for_a_stream_and_usage() {
    let client = streaming(vec![sse(&[&delta("{}", "\"stop\""), DONE])]);
    events(&client, "timeout = \"7s\"\nstream-idle-timeout = \"9s\"").await;
    let requests = client.requests.lock().unwrap();
    let Body::Json(body) = requests[0].body_ref() else {
        panic!("the body is not JSON");
    };
    assert_eq!(body["stream"], json!(true));
    assert_eq!(body["stream_options"], json!({"include_usage": true}));
    assert_eq!(requests[0].timeout_value(), Some(Duration::from_secs(7)));
    assert_eq!(
        requests[0].idle_timeout_value(),
        Some(Duration::from_secs(9))
    );
}

#[tokio::test]
async fn text_pieces_then_end_with_the_whole_message() {
    let client = streaming(vec![sse(&[
        &delta("{\"role\":\"assistant\",\"content\":\"\"}", "null"),
        &delta("{\"content\":\"Hel\"}", "null"),
        &delta("{\"content\":\"lo\"}", "null"),
        &delta("{}", "\"stop\""),
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":4}}\n\n",
        DONE,
    ])]);
    let events = events(&client, "").await;
    assert_eq!(events[..2], [text("Hel"), text("lo")]);
    assert_eq!(events.len(), 3);
    let response = end(&events);
    assert_eq!(response.message, Message::assistant("Hello"));
    assert_eq!(response.stop_reason, StopReason::End);
    assert_eq!(response.usage, Usage::new(3, 4));
    assert_eq!(response.model, "served");
}

#[tokio::test]
async fn missing_usage_counts_as_zero_and_finish_reasons_map() {
    for (finish, stop_reason) in [
        ("\"length\"", StopReason::MaxTokens),
        ("\"tool_calls\"", StopReason::ToolUse),
        ("\"content_filter\"", StopReason::Refusal),
        ("\"other\"", StopReason::Other),
    ] {
        // Without `[DONE]`: the end of the body after a finish reason is enough.
        let client = streaming(vec![sse(&[&delta("{}", finish)])]);
        let events = events(&client, "").await;
        let response = end(&events);
        assert_eq!(response.stop_reason, stop_reason, "{finish}");
        assert_eq!(response.usage, Usage::default());
        assert!(response.message.content.is_empty());
    }

    let client = streaming(vec![sse(&[
        &delta("{\"refusal\":\"No.\"}", "null"),
        &delta("{}", "\"stop\""),
        DONE,
    ])]);
    let events = events(&client, "").await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(end(&events).stop_reason, StopReason::Refusal);
}

#[tokio::test]
async fn a_stream_without_finish_reason_is_unavailable() {
    for tail in [DONE, ""] {
        let client = streaming(vec![sse(&[&delta("{\"content\":\"Hel\"}", "null"), tail])]);
        let events = events(&client, "").await;
        assert_eq!(events, [text("Hel"), Err(AiError::Unavailable)], "{tail:?}");
    }
}

#[tokio::test]
async fn an_error_event_is_unavailable_and_shows_no_text() {
    let client = streaming(vec![sse(&[
        "data: {\"error\":{\"message\":\"SECRET\"}}\n\n",
        &delta("{}", "\"stop\""),
    ])]);
    let events = events(&client, "").await;
    assert_eq!(events, [Err(AiError::Unavailable)]);
}

#[tokio::test]
async fn an_html_or_json_200_is_a_decode_error_without_the_body() {
    for content_type in ["text/html", "application/json"] {
        let chunks = vec![Ok(b"SECRET".to_vec())];
        let client = streaming(vec![Ok((200, content_type, chunks))]);
        let model = OpenAiModel::with_client(settings(""), client);
        let error = model
            .stream(ChatRequest::user("Hi"))
            .await
            .expect_err("not an event stream");
        assert_eq!(error, AiError::Decode, "{content_type}");
    }
    // An event that is not JSON.
    let client = streaming(vec![sse(&["data: SECRET\n\n"])]);
    assert_eq!(events(&client, "").await, [Err(AiError::Decode)]);
}

#[tokio::test]
async fn an_endless_line_is_too_large() {
    let chunks = (0..100).map(|_| Ok(vec![b'x'; 64])).collect();
    let client = streaming(vec![Ok((200, "text/event-stream", chunks))]);
    let events = events(&client, "max-response-bytes = 1024").await;
    assert_eq!(events, [Err(AiError::ResponseTooLarge)]);
}

#[tokio::test(start_paused = true)]
async fn a_429_while_opening_is_retried() {
    let client = streaming(vec![
        Ok((429, "application/json", Vec::new())),
        Err(HttpClientError::Connect),
        sse(&[&delta("{}", "\"stop\""), DONE]),
    ]);
    end(&events(&client, "").await);
    assert_eq!(client.requests.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_failure_after_the_first_piece_is_not() {
    let piece = delta("{\"content\":\"Hel\"}", "null").into_bytes();
    for (failure, error) in [
        (HttpClientError::Connect, AiError::Unavailable),
        (HttpClientError::Timeout, AiError::Timeout),
        (HttpClientError::TooLarge, AiError::ResponseTooLarge),
    ] {
        let chunks = vec![Ok(piece.clone()), Err(failure)];
        let client = streaming(vec![Ok((200, "text/event-stream", chunks))]);
        assert_eq!(events(&client, "").await, [text("Hel"), Err(error)]);
        assert_eq!(client.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_client_without_streaming_is_unsupported() {
    let client = Scripted::new(Vec::new());
    let error = model("", &client)
        .stream(ChatRequest::user("Hi"))
        .await
        .expect_err("no streaming");
    assert_eq!(error, AiError::Unsupported);
    assert_eq!(client.calls(), 0);
}

/// The same for a stream; run like [`live_openai_chat`].
#[tokio::test]
#[ignore = "calls a real provider"]
async fn live_stream_openai() {
    let var = |name: &str| std::env::var(format!("OXBLOOM_LIVE_OPENAI_{name}")).ok();
    let model = var("MODEL").expect("OXBLOOM_LIVE_OPENAI_MODEL");
    let mut toml = format!("[ai]\nkind = \"openai\"\nmodel = {model:?}\n");
    for (name, key) in [("API_KEY", "api-key"), ("BASE_URL", "base-url")] {
        if let Some(value) = var(name) {
            toml.push_str(&format!("{key} = {value:?}\n"));
        }
    }
    let config = Config::from_str(&toml).expect("valid TOML");
    let mut settings = AiSettings::from_config(&config).expect("valid settings");
    let model = OpenAiModel::new(settings.providers.remove(0), None).expect("a client");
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

fn calls_reply(arguments: &str, finish_reason: &str) -> Result<Response, HttpClientError> {
    let reply = json!({"choices": [{
        "message": {"role": "assistant", "content": null, "tool_calls": [
            {"id": "c1", "type": "function",
             "function": {"name": "weather", "arguments": arguments}},
        ]},
        "finish_reason": finish_reason,
    }]});
    response(200, &reply.to_string())
}

async fn answer(result: Result<Response, HttpClientError>) -> Result<ChatResponse, AiError> {
    let client = Scripted::new(vec![result]);
    model("", &client).chat(ChatRequest::user("Hi")).await
}

#[tokio::test]
async fn sends_tools_and_the_output_schema() {
    let client = Scripted::new(vec![response(200, REPLY)]);
    let request = ChatRequest::user("Hi")
        .tool(ToolSpec::new::<City>("weather", "The weather"))
        .output::<City>();
    model("", &client).chat(request).await.unwrap();

    let body = client.body();
    assert_eq!(
        body["tools"],
        json!([{"type": "function", "function": {
            "name": "weather", "description": "The weather", "parameters": City::schema(),
        }}])
    );
    assert_eq!(
        body["response_format"],
        json!({"type": "json_schema", "json_schema": {
            "name": "output", "strict": true, "schema": City::schema(),
        }})
    );
}

#[tokio::test]
async fn a_request_without_tools_or_schema_names_neither() {
    let client = Scripted::new(vec![response(200, REPLY)]);
    model("", &client)
        .chat(ChatRequest::user("Hi"))
        .await
        .unwrap();
    let body = client.body();
    assert_eq!(body.get("tools"), None);
    assert_eq!(body.get("response_format"), None);
}

#[tokio::test]
async fn sends_calls_and_results_back() {
    let client = Scripted::new(vec![response(200, REPLY)]);
    let calls = vec![
        ContentPart::ToolUse(ToolCall::new("c1", "weather", json!({"name": "Hamburg"}))),
        ContentPart::ToolUse(ToolCall::new("c2", "now", json!({}))),
    ];
    let results = vec![
        ContentPart::Text("And?".into()),
        ContentPart::ToolResult(ToolResult::new("c1", "rain")),
        ContentPart::ToolResult(ToolResult::error("c2", "no clock")),
    ];
    let request = ChatRequest::user("Hi")
        .message(Message::new(Role::Assistant, calls))
        .message(Message::new(Role::User, results));
    model("", &client).chat(request).await.unwrap();

    assert_eq!(
        client.body()["messages"],
        json!([
            {"role": "user", "content": "Hi"},
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "c1", "type": "function",
                 "function": {"name": "weather", "arguments": "{\"name\":\"Hamburg\"}"}},
                {"id": "c2", "type": "function",
                 "function": {"name": "now", "arguments": "{}"}},
            ]},
            {"role": "tool", "tool_call_id": "c1", "content": "rain"},
            {"role": "tool", "tool_call_id": "c2", "content": "no clock"},
            {"role": "user", "content": "And?"},
        ])
    );
}

#[tokio::test]
async fn reads_tool_calls_whatever_the_finish_reason_calls_them() {
    for finish_reason in ["tool_calls", "stop", "function_call"] {
        let reply = answer(calls_reply(r#"{"name":"Hamburg"}"#, finish_reason))
            .await
            .unwrap();
        assert_eq!(reply.stop_reason, StopReason::ToolUse, "{finish_reason}");
        assert_eq!(
            reply.message.content,
            [ContentPart::ToolUse(ToolCall::new(
                "c1",
                "weather",
                json!({"name": "Hamburg"})
            ))]
        );
    }
}

#[tokio::test]
async fn empty_arguments_are_an_empty_object() {
    let reply = answer(calls_reply("", "tool_calls")).await.unwrap();
    assert_eq!(reply.tool_calls().next().unwrap().input, json!({}));
}

#[tokio::test]
async fn arguments_that_are_not_json_are_kept_as_text_unless_cut_off() {
    let reply = answer(calls_reply("{\"na", "tool_calls")).await.unwrap();
    assert_eq!(reply.stop_reason, StopReason::ToolUse);
    assert_eq!(reply.tool_calls().next().unwrap().input, json!("{\"na"));

    for arguments in ["{\"na", ""] {
        let reply = answer(calls_reply(arguments, "length")).await.unwrap();
        assert_eq!(reply.stop_reason, StopReason::MaxTokens);
        assert_eq!(reply.message.content, []);
    }
}

#[tokio::test]
async fn streamed_arguments_that_are_not_json_are_kept_as_text() {
    let client = streaming(vec![sse(&[
        &fragments(json!([first(0, "c1", "{\"na")])),
        &delta("{}", "\"tool_calls\""),
    ])]);
    let events = events(&client, "").await;
    let call = end(&events).tool_calls().next().unwrap();
    assert_eq!(call.input, json!("{\"na"));
}

#[tokio::test]
async fn the_loop_tells_the_model_about_bad_arguments_and_goes_on() {
    #[derive(Schema, serde::Deserialize)]
    struct Place {
        name: String,
    }
    let weather = Tool::new("weather", "The weather", |place: Place| async move {
        Ok::<_, ()>(place.name)
    });
    let client = Scripted::new(vec![
        calls_reply("{\"na", "tool_calls"),
        response(200, REPLY),
    ]);
    let model = model("", &client);

    let done = ToolLoop::new(&model)
        .tool(weather)
        .run(ChatRequest::user("Hi"))
        .await
        .unwrap();

    assert_eq!(done.response.text(), "Hello");
    let requests = client.requests.lock().unwrap();
    let Body::Json(body) = requests[1].body_ref() else {
        panic!("the body is not JSON")
    };
    let messages = &body["messages"];
    // Not what the model wrote: a server may refuse arguments that are no JSON object.
    assert_eq!(messages[1]["tool_calls"][0]["function"]["arguments"], "{}");
    assert_eq!(messages[2]["content"], "the call failed");
}

#[tokio::test]
async fn a_call_without_an_id_or_a_name_is_a_decode_error() {
    for call in [
        json!({"function": {"name": "now", "arguments": "{}"}}),
        json!({"id": "", "function": {"name": "now", "arguments": "{}"}}),
        json!({"id": "c1", "function": {"arguments": "{}"}}),
        json!({"id": "c1"}),
    ] {
        let reply = json!({"choices": [{
            "message": {"tool_calls": [call]}, "finish_reason": "tool_calls",
        }]});
        let error = answer(response(200, &reply.to_string())).await;
        assert_eq!(error.unwrap_err(), AiError::Decode, "{reply}");
    }
}

/// One event with fragments of tool calls.
fn fragments(calls: Value) -> String {
    delta(&json!({"tool_calls": calls}).to_string(), "null")
}

fn first(index: u64, id: &str, arguments: &str) -> Value {
    json!({"index": index, "id": id, "type": "function",
           "function": {"name": "weather", "arguments": arguments}})
}

fn more(index: u64, arguments: &str) -> Value {
    json!({"index": index, "function": {"arguments": arguments}})
}

fn part(id: &str, city: &str) -> Result<ChatEvent, AiError> {
    let call = ToolCall::new(id, "weather", json!({"name": city}));
    Ok(ChatEvent::Part(ContentPart::ToolUse(call)))
}

#[tokio::test]
async fn a_split_call_is_one_part_after_the_text() {
    let client = streaming(vec![sse(&[
        &delta("{\"content\":\"Let me see\"}", "null"),
        &fragments(json!([first(0, "c1", "{\"na")])),
        &fragments(json!([more(0, "me\":\"Ham")])),
        &fragments(json!([more(0, "burg\"}")])),
        &delta("{}", "\"stop\""),
        DONE,
    ])]);
    let events = events(&client, "").await;
    assert_eq!(events[..2], [text("Let me see"), part("c1", "Hamburg")]);
    assert_eq!(events.len(), 3);
    let response = end(&events);
    assert_eq!(response.stop_reason, StopReason::ToolUse);
    assert_eq!(response.text(), "Let me see");
    assert_eq!(response.tool_calls().count(), 1);
}

#[tokio::test]
async fn interleaved_calls_come_in_index_order() {
    let client = streaming(vec![sse(&[
        &fragments(json!([first(1, "c2", "{\"name\":")])),
        &fragments(json!([first(0, "c1", "{\"name\":")])),
        &fragments(json!([more(1, "\"Kiel\"}"), more(0, "\"Bonn\"}")])),
        &delta("{}", "\"tool_calls\""),
    ])]);
    let events = events(&client, "").await;
    assert_eq!(events[..2], [part("c1", "Bonn"), part("c2", "Kiel")]);
    assert_eq!(events.len(), 3);
}

#[tokio::test]
async fn calls_without_an_index_are_told_apart_by_their_ids() {
    let call = |id: &str, city: &str| {
        json!({"id": id, "function": {
            "name": "weather", "arguments": format!("{{\"name\":\"{city}\"}}"),
        }})
    };
    let client = streaming(vec![sse(&[
        &fragments(json!([call("c1", "Bonn")])),
        &fragments(json!([call("c2", "Kiel")])),
        &delta("{}", "\"tool_calls\""),
    ])]);
    let events = events(&client, "").await;
    assert_eq!(events[..2], [part("c1", "Bonn"), part("c2", "Kiel")]);
}

#[tokio::test]
async fn streamed_arguments_may_be_empty_but_an_id_has_to_be_there() {
    let client = streaming(vec![sse(&[
        &fragments(json!([first(0, "c1", "")])),
        &delta("{}", "\"tool_calls\""),
    ])]);
    let response = events(&client, "").await;
    assert_eq!(end(&response).tool_calls().next().unwrap().input, json!({}));

    let client = streaming(vec![sse(&[
        &fragments(json!([{"index": 0, "function": {"name": "weather", "arguments": "{}"}}])),
        &delta("{}", "\"tool_calls\""),
    ])]);
    assert_eq!(events(&client, "").await, [Err(AiError::Decode)]);
}

#[tokio::test]
async fn the_token_limit_drops_the_unfinished_call() {
    let client = streaming(vec![sse(&[
        &fragments(json!([first(0, "c1", "{\"name\":\"Bonn\"}")])),
        &fragments(json!([first(1, "c2", "{\"na")])),
        &delta("{}", "\"length\""),
        DONE,
    ])]);
    let events = events(&client, "").await;
    assert_eq!(events[..1], [part("c1", "Bonn")]);
    assert_eq!(events.len(), 2);
    assert_eq!(end(&events).stop_reason, StopReason::MaxTokens);
}

#[tokio::test]
async fn arguments_count_against_the_response_limit() {
    let fragment = fragments(json!([more(0, &"x".repeat(200))]));
    let chunks = vec![fragment.as_str(); 10];
    let client = streaming(vec![sse(&chunks)]);
    let events = events(&client, "max-response-bytes = 1024").await;
    assert_eq!(events, [Err(AiError::ResponseTooLarge)]);
}

#[tokio::test]
async fn calls_that_share_an_index_are_told_apart_by_their_ids() {
    let client = streaming(vec![sse(&[
        &fragments(json!([first(0, "c1", "")])),
        &fragments(json!([first(0, "c2", "{\"name\":")])),
        &fragments(json!([more(0, "\"Kiel\"}")])),
        &delta("{}", "\"tool_calls\""),
    ])]);
    let events = events(&client, "").await;
    assert_eq!(events.len(), 3, "{events:?}");
    let calls: Vec<_> = end(&events).tool_calls().collect();
    assert_eq!(
        calls,
        [
            &ToolCall::new("c1", "weather", json!({})),
            &ToolCall::new("c2", "weather", json!({"name": "Kiel"})),
        ]
    );
}
