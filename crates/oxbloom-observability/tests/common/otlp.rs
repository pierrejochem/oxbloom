//! A scripted `HttpClient` and small helpers for the OTLP exporter tests.

#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use oxbloom_http_client::{HttpClient, HttpClientError, Request, Response};
use oxbloom_observability::{FinishedSpan, MeterRegistry, OtlpSettings, Tags, TraceContext};
use tokio::time::Instant;

/// What the client does on one call. The last step repeats.
#[derive(Clone, Debug)]
pub enum Step {
    /// Answers with this status and a `location` header.
    Status(u16),
    /// Fails with this error.
    Error(HttpClientError),
    /// Never answers.
    Hang,
    /// Panics.
    Panic,
}

/// One request the client got.
#[derive(Clone, Debug)]
pub struct Sent {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub at: Instant,
}

/// An `HttpClient` that follows a script of steps and records every request.
pub struct ScriptedClient {
    steps: Vec<Step>,
    calls: AtomicUsize,
    sent: Mutex<Vec<Sent>>,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
}

impl ScriptedClient {
    pub fn new(steps: Vec<Step>) -> Arc<ScriptedClient> {
        assert!(!steps.is_empty(), "a script needs at least one step");
        Arc::new(ScriptedClient {
            steps,
            calls: AtomicUsize::new(0),
            sent: Mutex::new(Vec::new()),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
        })
    }

    /// Every request so far, in order.
    pub fn requests(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }

    /// The spans of every request body so far, in order.
    pub fn spans(&self) -> Vec<serde_json::Value> {
        self.requests()
            .iter()
            .flat_map(|sent| {
                let body: serde_json::Value = serde_json::from_slice(&sent.body).unwrap();
                body["resourceSpans"][0]["scopeSpans"][0]["spans"]
                    .as_array()
                    .unwrap()
                    .clone()
            })
            .collect()
    }

    /// The largest number of calls that ran at the same time.
    pub fn max_in_flight(&self) -> usize {
        self.max_in_flight.load(Ordering::SeqCst)
    }
}

/// Lowers the in-flight count when a call ends or is dropped.
struct InFlight<'a>(&'a AtomicUsize);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl HttpClient for ScriptedClient {
    async fn execute(&self, request: Request) -> Result<Response, HttpClientError> {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(now, Ordering::SeqCst);
        let _guard = InFlight(&self.in_flight);
        let body = match request.body_ref() {
            oxbloom_http_client::Body::Bytes(bytes) => bytes.clone(),
            other => panic!("the exporter sends bytes, not {other:?}"),
        };
        self.sent.lock().unwrap().push(Sent {
            method: request.method().to_string(),
            url: request.url().to_owned(),
            headers: request
                .headers()
                .iter()
                .map(|(name, value)| (name.as_str().to_owned(), value.to_str().unwrap().to_owned()))
                .collect(),
            body,
            at: Instant::now(),
        });
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let step = self.steps[call.min(self.steps.len() - 1)].clone();
        match step {
            Step::Status(code) => {
                let mut headers = http::HeaderMap::new();
                headers.insert("location", "https://elsewhere.test/".parse().unwrap());
                Ok(Response::new(
                    http::StatusCode::from_u16(code).unwrap(),
                    headers,
                    Vec::new(),
                ))
            }
            Step::Error(error) => Err(error),
            Step::Hang => std::future::pending().await,
            Step::Panic => panic!("the scripted client panics"),
        }
    }
}

/// A finished span of a new root context.
pub fn span() -> FinishedSpan {
    FinishedSpan::new(
        &TraceContext::new_root(),
        1_000,
        2_000,
        Some("/orders/{id}"),
        Some(200),
        "GET",
    )
}

/// The count of the drop counter with this reason.
pub fn dropped(registry: &MeterRegistry, reason: &str) -> u64 {
    registry
        .counter(
            "oxbloom.tracing.spans.dropped",
            Tags::of([("reason", reason)]),
        )
        .unwrap()
        .count()
}

/// Settings with the endpoint `https://collector.test/otlp` and the given sizes.
pub fn settings(batch_size: usize, max_queue_size: usize) -> OtlpSettings {
    let mut settings = OtlpSettings::default();
    settings.endpoint = Some("https://collector.test/otlp".to_owned());
    settings.batch_size = batch_size;
    settings.max_queue_size = max_queue_size;
    settings
}
