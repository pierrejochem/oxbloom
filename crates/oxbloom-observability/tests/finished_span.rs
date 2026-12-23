//! The span sink, the finished span and its constructor.

use std::sync::{Arc, Mutex};

use oxbloom_observability::{FinishedSpan, SpanSink, TraceContext};

const VALID: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

fn context() -> TraceContext {
    TraceContext::parse_traceparent(VALID).unwrap().child()
}

#[test]
fn new_copies_the_context_ids_parent_and_tracestate() {
    let ctx = context();
    let span = FinishedSpan::new(&ctx, 10, 20, Some("/users/{id}"), Some(200), "GET");
    assert_eq!(span.trace_id, ctx.trace_id);
    assert_eq!(span.span_id, ctx.span_id);
    assert_eq!(span.parent_span_id, ctx.parent_span_id);
    assert!(span.parent_span_id.is_some());
    assert_eq!(span.start_unix_nanos, 10);
    assert_eq!(span.end_unix_nanos, 20);
    assert_eq!(span.method, "GET");
    assert_eq!(span.route.as_deref(), Some("/users/{id}"));
    assert_eq!(span.status, Some(200));
    assert!(!span.dropped);
    assert_eq!(span.tracestate.as_deref(), ctx.tracestate());
}

#[test]
fn method_is_mapped_to_the_otlp_names() {
    let ctx = context();
    let method = |text: &str| FinishedSpan::new(&ctx, 0, 0, None, None, text).method;
    for name in [
        "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "TRACE", "CONNECT",
    ] {
        assert_eq!(method(name), name);
    }
    for other in ["OTHER", "brew", "get", ""] {
        assert_eq!(method(other), "_OTHER", "{other:?}");
    }
}

#[test]
fn route_attribute_is_cut_at_128_bytes() {
    let ctx = context();
    let long = "é/".repeat(150);
    assert_eq!(long.len(), 450);
    let span = FinishedSpan::new(&ctx, 0, 0, Some(&long), None, "GET");
    let route = span.route.unwrap();
    assert!(route.len() <= 128);
    assert!(long.is_char_boundary(route.len()));
    assert!(long.starts_with(&route));
    assert!(route.len() >= 126);

    let exact = "a".repeat(128);
    let span = FinishedSpan::new(&ctx, 0, 0, Some(&exact), None, "GET");
    assert_eq!(span.route.as_deref(), Some(exact.as_str()));
}

#[test]
fn debug_shows_only_the_tracestate_length() {
    let mut span = FinishedSpan::new(&context(), 0, 0, None, None, "GET");
    span.tracestate = Some(Arc::from("k=secret"));
    let text = format!("{span:?}");
    assert!(text.contains("tracestate_len: Some(8)"), "{text}");
    assert!(!text.contains("secret"), "{text}");
}

#[derive(Default)]
struct Collect(Mutex<Vec<FinishedSpan>>);

impl SpanSink for Collect {
    fn finish(&self, span: FinishedSpan) {
        self.0.lock().unwrap().push(span);
    }
}

#[test]
fn a_sink_receives_finished_spans() {
    let collect = Arc::new(Collect::default());
    let sink: Arc<dyn SpanSink> = collect.clone();
    let span = FinishedSpan::new(&context(), 1, 2, None, Some(204), "POST");
    sink.finish(span.clone());
    assert_eq!(*collect.0.lock().unwrap(), vec![span]);
}
