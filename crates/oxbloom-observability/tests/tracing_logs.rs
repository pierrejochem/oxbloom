//! The trace ids in the real log output of `oxbloom-logging`, and hostile trace headers. This
//! test has its own test binary because it captures events: every test installs its scoped
//! subscriber before the first event, and nothing here installs the global subscriber.

use std::collections::HashSet;
use std::io;
use std::sync::{Arc, Mutex};

use http::HeaderValue;
use oxbloom_config::Config;
use oxbloom_logging::__private::scoped;
use oxbloom_observability::{TraceContext, TracingFilter};
use oxbloom_web::{App, HttpMethod, Request, RequestLogFilter, Response, Route};
use serde_json::Value;
use tracing::Instrument;
use tracing::dispatcher::DefaultGuard;
use tracing_subscriber::fmt::MakeWriter;

const JSON: &str = "[logging.console]\nformat = \"json\"\n";

#[derive(Clone, Default)]
struct Out(Arc<Mutex<Vec<u8>>>);

impl Out {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    fn json(&self) -> Vec<Value> {
        self.text()
            .lines()
            .map(|line| serde_json::from_str(line).expect("each line is valid JSON"))
            .collect()
    }
}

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

/// Installs the logging subscriber of `toml` on this thread.
fn logging(toml: &str) -> (Out, DefaultGuard) {
    let out = Out::default();
    let (dispatch, _) = scoped(&Config::from_str(toml).unwrap(), out.clone()).unwrap();
    let guard = tracing::dispatcher::set_default(&dispatch);
    (out, guard)
}

fn boom() -> &'static str {
    panic!("handler boom")
}

/// The ids the handler sees, as `trace_id span_id`.
fn ids() -> String {
    TraceContext::current()
        .map(|c| format!("{} {}", c.trace_id, c.span_id))
        .unwrap_or_default()
}

fn app(filter: TracingFilter) -> App {
    App::new()
        .filter(filter)
        .filter(RequestLogFilter::new(tracing::Level::INFO, Vec::new()))
        .route(Route::new(HttpMethod::Get, "/work", |_| async {
            tracing::info!(target: "app", "in handler");
            ids()
        }))
        .unwrap()
        .route(Route::new(HttpMethod::Get, "/child", |_| async {
            async { tracing::info!(target: "app", "in child") }
                .instrument(tracing::info_span!(target: "app", "child", n = 1))
                .await;
            ids()
        }))
        .unwrap()
        .route(Route::new(HttpMethod::Get, "/warn", |_| async {
            tracing::warn!(target: "app", "careful");
            ids()
        }))
        .unwrap()
        .route(Route::new(HttpMethod::Get, "/boom", |_| async { boom() }))
        .unwrap()
}

fn body(res: &Response) -> (String, String) {
    let text = String::from_utf8(res.body().to_vec()).unwrap();
    let (trace, span) = text.split_once(' ').expect("the handler saw a context");
    (trace.to_owned(), span.to_owned())
}

fn line<'a>(lines: &'a [Value], message: &str) -> &'a Value {
    lines
        .iter()
        .find(|l| l["message"].as_str().is_some_and(|m| m.contains(message)))
        .unwrap_or_else(|| panic!("no line with {message}: {lines:?}"))
}

fn request_line(lines: &[Value]) -> &Value {
    lines
        .iter()
        .find(|l| l["target"] == "oxbloom::web::request")
        .unwrap_or_else(|| panic!("no request log line: {lines:?}"))
}

#[tokio::test(flavor = "current_thread")]
async fn json_lines_inside_the_request_carry_the_ids_and_lines_outside_do_not() {
    let (out, _guard) = logging(JSON);
    tracing::info!(target: "app", "before");
    let res = app(TracingFilter::new())
        .handle(Request::new(HttpMethod::Get, "/work"))
        .await;
    tracing::info!(target: "app", "after");
    let (trace, span) = body(&res);
    let lines = out.json();
    for outside in ["before", "after"] {
        let l = line(&lines, outside);
        assert!(
            l.get("trace_id").is_none() && l.get("span_id").is_none(),
            "{l}"
        );
    }
    for inside in [line(&lines, "in handler"), request_line(&lines)] {
        assert_eq!(inside["trace_id"], trace.as_str(), "{inside}");
        assert_eq!(inside["span_id"], span.as_str(), "{inside}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_line_in_a_child_span_of_the_request_has_the_ids() {
    let (out, _guard) = logging(JSON);
    let res = app(TracingFilter::new())
        .handle(Request::new(HttpMethod::Get, "/child"))
        .await;
    let (trace, span) = body(&res);
    let lines = out.json();
    let child = line(&lines, "in child");
    assert_eq!(child["trace_id"], trace.as_str());
    assert_eq!(child["span_id"], span.as_str());
}

#[tokio::test(flavor = "current_thread")]
async fn text_lines_inside_the_request_carry_the_ids() {
    let (out, _guard) = logging("[logging.console]\nformat = \"full\"\ncolor = \"never\"\n");
    tracing::info!(target: "app", "before");
    let res = app(TracingFilter::new())
        .handle(Request::new(HttpMethod::Get, "/work"))
        .await;
    let (trace, span) = body(&res);
    let text = out.text();
    let handler = text
        .lines()
        .find(|l| l.contains("in handler"))
        .expect("the handler line");
    assert!(
        handler.contains(&format!("http.request{{trace_id={trace} span_id={span}")),
        "{handler}"
    );
    let before = text.lines().find(|l| l.contains("before")).unwrap();
    assert!(!before.contains("trace_id"), "{before}");
}

#[tokio::test(flavor = "current_thread")]
async fn ids_are_logged_with_root_level_warn() {
    let (out, _guard) = logging(&format!("{JSON}[logging.level]\nroot = \"warn\"\n"));
    let res = app(TracingFilter::new())
        .handle(Request::new(HttpMethod::Get, "/warn"))
        .await;
    let (trace, span) = body(&res);
    let lines = out.json();
    let warn = line(&lines, "careful");
    assert_eq!(warn["trace_id"], trace.as_str());
    assert_eq!(warn["span_id"], span.as_str());
}

#[tokio::test(flavor = "current_thread")]
async fn a_directive_for_oxbloom_trace_off_removes_the_ids() {
    let (out, _guard) = logging(&format!(
        "{JSON}[logging.level]\nroot = \"warn\"\n\"oxbloom::trace\" = \"off\"\n"
    ));
    let res = app(TracingFilter::new())
        .handle(Request::new(HttpMethod::Get, "/warn"))
        .await;
    // The context still reaches the handler; only the span and so the logged ids are gone.
    let (trace, _) = body(&res);
    assert_eq!(trace.len(), 32);
    let lines = out.json();
    let warn = line(&lines, "careful");
    assert!(
        warn.get("trace_id").is_none() && warn.get("span_id").is_none(),
        "{warn}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_panic_event_and_the_request_log_line_carry_the_ids() {
    let (out, _guard) = logging(JSON);
    let res = app(TracingFilter::new())
        .handle(Request::new(HttpMethod::Get, "/boom"))
        .await;
    assert_eq!(res.status(), 500);
    let lines = out.json();
    let panic = line(&lines, "request panicked");
    let trace = panic["trace_id"]
        .as_str()
        .expect("the panic line has a trace id");
    assert_eq!(trace.len(), 32);
    assert_eq!(panic["span_id"].as_str().map(str::len), Some(16));
    let request = request_line(&lines);
    assert_eq!(request["trace_id"], trace);
    assert_eq!(request["span_id"], panic["span_id"]);
}

#[tokio::test(flavor = "current_thread")]
async fn hostile_trace_headers_never_reach_the_log_or_the_response() {
    const HOSTILE_TRACE: &str = "deadbeefdeadbeefdeadbeefdeadbeef";
    const HOSTILE_SPAN: &str = "badc0ffeebadc0ff";
    let (out, _guard) = logging(JSON);
    let app = app(TracingFilter::new());
    let valid_hostile = format!("00-{HOSTILE_TRACE}-{HOSTILE_SPAN}-01");
    let ten_kb = format!(
        "00-{HOSTILE_TRACE}-{HOSTILE_SPAN}-01-{}",
        "INJECTED".repeat(1280)
    );
    let mut invalid_bytes = format!("00-{HOSTILE_TRACE}-{HOSTILE_SPAN}-01").into_bytes();
    invalid_bytes.splice(10..10, [0xff, 0xfe]);
    invalid_bytes.extend_from_slice(b"INJECTED");
    let hostile_traceparents: Vec<Vec<Vec<u8>>> = vec![
        vec![format!("{valid_hostile}\tINJECTED").into_bytes()],
        vec![format!("00-\"INJECTED\\}}{{{HOSTILE_TRACE}-{HOSTILE_SPAN}-01").into_bytes()],
        vec![ten_kb.clone().into_bytes()],
        vec![invalid_bytes.clone()],
        vec![
            valid_hostile.clone().into_bytes(),
            valid_hostile.clone().into_bytes(),
        ],
        vec![valid_hostile.to_uppercase().into_bytes()],
    ];
    let hostile_tracestates: Vec<Vec<u8>> = vec![
        b"a=INJECTED\t\"}{\\".to_vec(),
        ten_kb.into_bytes(),
        invalid_bytes,
        format!("a=INJECTED-{HOSTILE_TRACE}").into_bytes(),
    ];

    let mut traces = HashSet::new();
    for (n, traceparents) in hostile_traceparents.iter().enumerate() {
        let mut req = Request::new(HttpMethod::Get, "/work");
        for value in traceparents {
            req.headers
                .append("traceparent", HeaderValue::from_bytes(value).unwrap());
        }
        let state = &hostile_tracestates[n % hostile_tracestates.len()];
        req.headers
            .append("tracestate", HeaderValue::from_bytes(state).unwrap());
        let res = app.handle(req).await;
        let (trace, _) = body(&res);
        assert_ne!(trace, HOSTILE_TRACE);
        assert!(traces.insert(trace), "request {n} has a fresh trace id");
        check_response(&res, &[HOSTILE_TRACE, HOSTILE_SPAN, "INJECTED"]);
    }
    // A kept tracestate is still never logged.
    let mut req = Request::new(HttpMethod::Get, "/work");
    req.headers.append(
        "traceparent",
        HeaderValue::from_static("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"),
    );
    req.headers.append(
        "tracestate",
        HeaderValue::from_static("a=INJECTED-deadbeef"),
    );
    let res = app.handle(req).await;
    check_response(&res, &["INJECTED"]);

    let text = out.text();
    for needle in [HOSTILE_TRACE, HOSTILE_SPAN, "INJECTED"] {
        assert!(!text.contains(needle), "{needle} reached the log: {text}");
    }
    let lines = out.json();
    assert_eq!(lines.len(), 2 * (hostile_traceparents.len() + 1), "{text}");
    let logged: HashSet<&str> = lines
        .iter()
        .map(|l| l["trace_id"].as_str().expect("every line has a trace id"))
        .collect();
    assert_eq!(logged.len(), hostile_traceparents.len() + 1);
    for trace in &traces {
        assert!(logged.contains(trace.as_str()));
    }
}

fn check_response(res: &Response, needles: &[&str]) {
    for (name, value) in res.headers() {
        let value = String::from_utf8_lossy(value.as_bytes());
        for needle in needles {
            assert!(!value.contains(needle), "{name}: {value}");
        }
    }
    let body = String::from_utf8_lossy(res.body());
    for needle in needles {
        assert!(!body.contains(needle), "{body}");
    }
}
