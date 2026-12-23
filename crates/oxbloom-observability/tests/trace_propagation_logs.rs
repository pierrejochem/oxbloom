//! The `TracePropagation` debug event in the real JSON output of `oxbloom-logging`. The event
//! fires inside a request, where the `http.request` span carries the ids of the request, and
//! the JSON format writes those ids last. The id of the outgoing call must survive under its own
//! key. This test has its own test binary because it captures events through a scoped
//! subscriber and nothing here installs the global subscriber.

use std::io;
use std::sync::{Arc, Mutex};

use http::{HeaderMap, StatusCode};
use oxbloom_config::Config;
use oxbloom_http_client::{HttpClient, HttpClientError, InterceptedClient, Request, Response};
use oxbloom_logging::__private::scoped;
use oxbloom_observability::{TraceContext, TracePropagation, TracingFilter};
use oxbloom_web::{App, HttpMethod, Route};
use serde_json::Value;
use tracing_subscriber::fmt::MakeWriter;

const CONFIG: &str = "[logging.console]\nformat = \"json\"\n[logging.level]\nroot = \"warn\"\n\"oxbloom::trace\" = \"debug\"\n";

#[derive(Clone, Default)]
struct Out(Arc<Mutex<Vec<u8>>>);

impl io::Write for Out {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Out {
    type Writer = Out;

    fn make_writer(&'a self) -> Out {
        self.clone()
    }
}

struct Stub;

#[async_trait::async_trait]
impl HttpClient for Stub {
    async fn execute(&self, _: Request) -> Result<Response, HttpClientError> {
        Ok(Response::new(StatusCode::OK, HeaderMap::new(), Vec::new()))
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_client_span_id_survives_in_json_next_to_the_request_ids() {
    let out = Out::default();
    let (dispatch, _) = scoped(&Config::from_str(CONFIG).unwrap(), out.clone()).unwrap();
    let _guard = tracing::dispatcher::set_default(&dispatch);
    let client: Arc<InterceptedClient> =
        Arc::new(InterceptedClient::new(Arc::new(Stub)).with(Arc::new(TracePropagation::new())));
    let app = App::new()
        .filter(TracingFilter::new())
        .route(Route::new(HttpMethod::Get, "/call", move |_| {
            let client = Arc::clone(&client);
            async move {
                client
                    .execute(Request::get("https://api.example.test/"))
                    .await
                    .unwrap();
                let context = TraceContext::current().expect("inside the request");
                format!("{} {}", context.trace_id, context.span_id)
            }
        }))
        .unwrap();

    let res = app
        .handle(oxbloom_web::Request::new(HttpMethod::Get, "/call"))
        .await;
    let body = String::from_utf8(res.body().to_vec()).unwrap();
    let (trace, request_span) = body.split_once(' ').unwrap();

    let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid JSON"))
        .collect();
    let event: Vec<&Value> = lines
        .iter()
        .filter(|l| l["target"] == "oxbloom::trace" && l["message"].is_string())
        .filter(|l| l["message"].as_str().unwrap().contains("outgoing request"))
        .collect();
    assert_eq!(event.len(), 1, "{text}");
    let event = event[0];
    let client_span = event["client_span_id"].as_str().expect("client_span_id");
    assert_eq!(client_span.len(), 16, "{event}");
    assert!(
        client_span
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "{event}"
    );
    assert_ne!(client_span, event["span_id"].as_str().unwrap(), "{event}");
    assert_eq!(event["span_id"], request_span, "{event}");
    assert_eq!(event["trace_id"], trace, "{event}");
}
