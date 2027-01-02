//! The OpenAI-compatible embeddings adapter: what goes over the wire and how replies and
//! failures map. No test calls a provider; `live_openai_embeddings` is ignored.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use http::{HeaderMap, Method, StatusCode};
use oxbloom_ai::{
    AiEmbeddings, AiError, AiSettings, EmbeddingModel, EmbeddingRequest, EmbeddingSettings,
    NamedEmbeddingModel, OpenAiEmbeddings, Usage, build_embedding_model,
};
use oxbloom_config::Config;
use oxbloom_http_client::{Body, HttpClient, HttpClientError, Request, Response};
use serde_json::{Value, json};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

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

    /// The JSON body of request `i`.
    fn body(&self, i: usize) -> Value {
        match self.requests.lock().unwrap()[i].body_ref() {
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

/// A reply with one vector of 2 numbers.
const TWO_NUMBERS: &str = r#"{"data":[{"index":0,"embedding":[1.0,2.0]}]}"#;

/// A reply with one `[i]` vector for each of the `count` inputs.
fn vectors(count: usize) -> Result<Response, HttpClientError> {
    let data: Vec<Value> = (0..count)
        .map(|i| json!({"index": i, "embedding": [i as f64]}))
        .collect();
    let body = json!({
        "model": "served",
        "data": data,
        "usage": {"prompt_tokens": count, "total_tokens": count},
    });
    response(200, &body.to_string())
}

fn settings(lines: &str) -> EmbeddingSettings {
    let toml = format!("[ai.embeddings]\nkind = \"openai\"\nmodel = \"configured\"\n{lines}");
    let config = Config::from_str(&toml).expect("valid TOML");
    let mut settings = AiSettings::from_config(&config).expect("valid settings");
    settings.embeddings.remove(0)
}

fn model(lines: &str, client: &Arc<Scripted>) -> OpenAiEmbeddings {
    OpenAiEmbeddings::with_client(settings(lines), client.clone())
}

fn texts(count: usize) -> EmbeddingRequest {
    EmbeddingRequest::new((0..count).map(|i| format!("text {i}")))
}

#[tokio::test]
async fn sends_url_body_and_key() {
    let client = Scripted::new(vec![vectors(2), response(200, TWO_NUMBERS)]);
    let model = model(
        "api-key = \"sk-1\"\nbase-url = \"https://gateway.example/v1/\"\ntimeout = \"7s\"\n\
         dimensions = 1",
        &client,
    );
    assert_eq!(
        (model.kind(), model.model()),
        ("openai", Some("configured"))
    );
    let reply = model
        .embed(EmbeddingRequest::new(["a", "b"]))
        .await
        .unwrap();
    assert_eq!(reply.vectors, [[0.0], [1.0]]);
    assert_eq!(reply.usage, Usage::new(2, 0));
    assert_eq!(reply.model, "served");
    let asked = EmbeddingRequest::new(["c"]).model("asked").dimensions(2);
    model.embed(asked).await.unwrap();

    assert_eq!(
        client.body(0),
        json!({"model": "configured", "input": ["a", "b"], "encoding_format": "float",
               "dimensions": 1})
    );
    assert_eq!(
        client.body(1),
        json!({"model": "asked", "input": ["c"], "encoding_format": "float", "dimensions": 2})
    );
    let requests = client.requests.lock().unwrap();
    assert_eq!(requests[0].method(), Method::POST);
    assert_eq!(requests[0].url(), "https://gateway.example/v1/embeddings");
    assert_eq!(requests[0].timeout_value(), Some(Duration::from_secs(7)));
    let key = &requests[0].headers()["authorization"];
    assert_eq!(key, "Bearer sk-1");
    assert!(key.is_sensitive());
}

#[tokio::test]
async fn without_key_and_dimensions_neither_is_sent() {
    let client = Scripted::new(vec![vectors(1)]);
    model("", &client).embed(texts(1)).await.unwrap();
    assert!(client.body(0).get("dimensions").is_none());
    assert!(
        client.requests.lock().unwrap()[0]
            .headers()
            .get("authorization")
            .is_none()
    );
}

#[tokio::test]
async fn vectors_follow_the_index() {
    let body = r#"{"data":[{"index":1,"embedding":[1.5]},{"index":0,"embedding":[0.5]}]}"#;
    let client = Scripted::new(vec![response(200, body)]);
    let reply = model("", &client).embed(texts(2)).await.unwrap();
    assert_eq!(reply.vectors, [[0.5], [1.5]]);
}

#[tokio::test]
async fn a_reply_without_usage_or_model() {
    let body = r#"{"data":[{"index":0,"embedding":[1]}]}"#;
    let client = Scripted::new(vec![response(200, body)]);
    let reply = model("", &client).embed(texts(1)).await.unwrap();
    assert_eq!(reply.usage, Usage::default());
    assert_eq!(reply.model, "configured");
}

#[tokio::test]
async fn long_lists_go_in_batches() {
    let client = Scripted::new(vec![vectors(32), vectors(32)]);
    let reply = model("", &client).embed(texts(64)).await.unwrap();
    assert_eq!(client.calls(), 2);
    assert_eq!(reply.vectors.len(), 64);
    assert_eq!(reply.vectors[33], [1.0]);
    assert_eq!(reply.usage, Usage::new(64, 0));
    assert_eq!(client.body(1)["input"][0], "text 32");

    let client = Scripted::new(vec![vectors(32), vectors(32), vectors(1)]);
    let reply = model("", &client).embed(texts(65)).await.unwrap();
    assert_eq!((client.calls(), reply.vectors.len()), (3, 65));

    let client = Scripted::new(vec![vectors(1), vectors(1)]);
    model("max-batch-size = 1", &client)
        .embed(texts(2))
        .await
        .unwrap();
    assert_eq!(client.calls(), 2);
}

#[tokio::test]
async fn a_failed_batch_fails_the_call() {
    let client = Scripted::new(vec![vectors(1), response(500, "{}")]);
    let result = model("max-batch-size = 1", &client).embed(texts(3)).await;
    assert_eq!(result, Err(AiError::Unavailable));
    assert_eq!(client.calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn each_batch_is_retried() {
    let client = Scripted::new(vec![
        response(429, "{}"),
        vectors(1),
        Err(HttpClientError::Connect),
        vectors(1),
    ]);
    let reply = model("max-batch-size = 1\nmax-retries = 1", &client)
        .embed(texts(2))
        .await
        .unwrap();
    assert_eq!((client.calls(), reply.vectors.len()), (4, 2));

    let client = Scripted::new(vec![Err(HttpClientError::Timeout)]);
    let result = model("", &client).embed(texts(1)).await;
    assert_eq!((result, client.calls()), (Err(AiError::Timeout), 1));

    let client = Scripted::new(vec![response(401, "{}")]);
    let result = model("", &client).embed(texts(1)).await;
    assert_eq!(result, Err(AiError::Authentication));
}

#[tokio::test]
async fn bad_replies_are_decode() {
    let item =
        |index: i64, embedding: &str| format!(r#"{{"index":{index},"embedding":{embedding}}}"#);
    let good = item(0, "[1.0]");
    let replies = [
        "not JSON".to_owned(),
        "{}".to_owned(),
        r#"{"data":[]}"#.to_owned(),
        format!(r#"{{"data":[{good}]}}"#),
        format!(r#"{{"data":[{good},{good}]}}"#),
        format!(r#"{{"data":[{good},{}]}}"#, item(2, "[1.0]")),
        format!(r#"{{"data":[{good},{}]}}"#, item(-1, "[1.0]")),
        format!(r#"{{"data":[{good},{{"embedding":[1.0]}}]}}"#),
        format!(
            r#"{{"data":[{good},{},{}]}}"#,
            item(1, "[1.0]"),
            item(1, "[1.0]")
        ),
        format!(r#"{{"data":[{good},{}]}}"#, item(1, "[]")),
        format!(r#"{{"data":[{good},{}]}}"#, item(1, "[1e40]")),
        format!(r#"{{"data":[{good},{}]}}"#, item(1, "[1e400]")),
        format!(r#"{{"data":[{good},{}]}}"#, item(1, "\"AAAA\"")),
        format!(r#"{{"data":[{good},{}]}}"#, item(1, "[1.0,2.0]")),
    ];
    for body in replies {
        let client = Scripted::new(vec![response(200, &body)]);
        let result = model("", &client).embed(texts(2)).await;
        assert_eq!(result, Err(AiError::Decode), "{body}");
    }

    let longer = r#"{"data":[{"index":0,"embedding":[1.0,2.0]}]}"#;
    let client = Scripted::new(vec![vectors(1), response(200, longer)]);
    let result = model("max-batch-size = 1", &client).embed(texts(2)).await;
    assert_eq!(result, Err(AiError::Decode));
}

#[tokio::test]
async fn a_server_that_ignores_the_dimensions_is_decode() {
    // `vectors` gives vectors of one number each.
    let client = Scripted::new(vec![vectors(2)]);
    let result = model("dimensions = 2", &client).embed(texts(2)).await;
    assert_eq!(result, Err(AiError::Decode), "from the settings");

    let client = Scripted::new(vec![vectors(2)]);
    let result = model("", &client).embed(texts(2).dimensions(2)).await;
    assert_eq!(result, Err(AiError::Decode), "from the request");

    let client = Scripted::new(vec![vectors(2)]);
    let result = model("dimensions = 2", &client)
        .embed(texts(2).dimensions(1))
        .await;
    assert!(result.is_ok(), "the request wins over the settings");
}

#[tokio::test]
async fn no_inputs_make_no_request() {
    let client = Scripted::new(Vec::new());
    let reply = model("", &client)
        .embed(EmbeddingRequest::default())
        .await
        .unwrap();
    assert!(reply.vectors.is_empty());
    assert_eq!(reply.usage, Usage::default());
    assert_eq!((reply.model.as_str(), client.calls()), ("configured", 0));
}

#[tokio::test]
async fn an_empty_input_is_invalid() {
    let client = Scripted::new(Vec::new());
    // Also in a later batch: nothing is sent.
    let result = model("max-batch-size = 1", &client)
        .embed(EmbeddingRequest::new(["a", ""]))
        .await;
    assert_eq!((result, client.calls()), (Err(AiError::InvalidRequest), 0));
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<String>>);

impl Visit for Capture {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let mut text = self.0.lock().unwrap();
        *text += &format!("{}={value:?} ", field.name());
    }
}

impl<S: Subscriber> Layer<S> for Capture {
    fn on_new_span(&self, attrs: &Attributes<'_>, _: &Id, _: Context<'_, S>) {
        *self.0.lock().unwrap() += attrs.metadata().name();
        attrs.record(&mut self.clone());
    }

    fn on_record(&self, _: &Id, values: &Record<'_>, _: Context<'_, S>) {
        values.record(&mut self.clone());
    }

    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        event.record(&mut self.clone());
    }
}

#[tokio::test]
async fn embeddings_are_not_logged() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let good = r#"{"data":[{"index":0,"embedding":[0.8125]}]}"#;
    let bad = r#"{"error":{"message":"REPLY-MARKER INPUT-MARKER 0.8125"}}"#;
    let client = Scripted::new(vec![
        response(200, good),
        response(400, bad),
        response(200, bad),
    ]);
    let model = model(
        "api-key = \"KEY-MARKER\"\nbase-url = \"https://host-marker.example/v1\"",
        &client,
    );
    let shown_model = format!("{model:?}");
    let models = AiEmbeddings::new(vec![NamedEmbeddingModel::new("a", Arc::new(model))]).unwrap();
    let model = models.get("a").unwrap();
    let request = EmbeddingRequest::new(["INPUT-MARKER"]);
    let reply = model.embed(request.clone()).await.unwrap();
    let refused = model.embed(request.clone()).await.unwrap_err();
    let garbled = model.embed(request.clone()).await.unwrap_err();

    let logged = capture.0.lock().unwrap().clone();
    assert!(logged.contains("ai.embed"), "{logged}");
    let text =
        format!("{logged} {shown_model} {models:?} {request:?} {reply:?} {refused:?} {garbled:?}");
    for marker in [
        "INPUT-MARKER",
        "REPLY-MARKER",
        "KEY-MARKER",
        "host-marker",
        "0.8125",
    ] {
        assert!(!text.contains(marker), "{marker}: {text}");
    }
}

#[tokio::test]
async fn new_and_build_limit_the_reply() {
    // A server on this machine that answers with more than the limit allows.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().take(2) {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0_u8; 4096]);
            let body = "x".repeat(200);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let lines = format!("base-url = \"http://{address}/v1\"\nmax-response-bytes = 100");
    let adapter = OpenAiEmbeddings::new(settings(&lines), None).unwrap();
    assert_eq!(
        adapter.embed(texts(1)).await,
        Err(AiError::ResponseTooLarge)
    );
    let built = build_embedding_model(settings(&lines), None).unwrap();
    assert_eq!(
        (built.kind(), built.model()),
        ("openai", Some("configured"))
    );
    assert_eq!(built.embed(texts(1)).await, Err(AiError::ResponseTooLarge));
}

/// Calls a real provider. Run it by hand with `OXBLOOM_LIVE_OPENAI_EMBEDDING_MODEL`, and if
/// needed `OXBLOOM_LIVE_OPENAI_API_KEY` and `OXBLOOM_LIVE_OPENAI_BASE_URL`, set:
/// `cargo test -p oxbloom-ai --features openai --test openai_embeddings -- --ignored`.
#[tokio::test]
#[ignore = "calls a real provider"]
async fn live_openai_embeddings() {
    let var = |name: &str| std::env::var(format!("OXBLOOM_LIVE_OPENAI_{name}")).ok();
    let name = var("EMBEDDING_MODEL").expect("OXBLOOM_LIVE_OPENAI_EMBEDDING_MODEL");
    let mut toml = format!("[ai.embeddings]\nkind = \"openai\"\nmodel = {name:?}\n");
    for (name, key) in [("API_KEY", "api-key"), ("BASE_URL", "base-url")] {
        if let Some(value) = var(name) {
            toml.push_str(&format!("{key} = {value:?}\n"));
        }
    }
    toml.push_str("max-batch-size = 2\n");
    let config = Config::from_str(&toml).expect("valid TOML");
    let mut settings = AiSettings::from_config(&config).expect("valid settings");
    let model = OpenAiEmbeddings::new(settings.embeddings.remove(0), None).unwrap();
    let reply = model
        .embed(EmbeddingRequest::new(["a cat", "a dog", "a car"]))
        .await
        .unwrap();
    assert_eq!(reply.vectors.len(), 3);
    assert!(reply.usage.input_tokens > 0);
}
