//! The trace ids that the JSON format lifts out of the span scope, and what the three text
//! formats print for span fields. Every test installs its scoped subscriber before the first
//! event. Nothing here installs the global subscriber.

use std::io;
use std::sync::{Arc, Mutex};

use oxbloom_config::Config;
use oxbloom_logging::__private::scoped;
use tracing::Dispatch;
use tracing_subscriber::fmt::MakeWriter;

const T: &str = "0af7651916cd43dd8448eb211c80319c";
const S: &str = "b7ad6b7169203331";
const JSON: &str = "[logging.console]\nformat = \"json\"\n";

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    fn take(&self) -> String {
        String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
    }
}

impl io::Write for Capture {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;

    fn make_writer(&'a self) -> Capture {
        self.clone()
    }
}

fn run(toml: &str, events: impl FnOnce()) -> String {
    let out = Capture::default();
    let (dispatch, _): (Dispatch, _) =
        scoped(&Config::from_str(toml).unwrap(), out.clone()).unwrap();
    tracing::dispatcher::with_default(&dispatch, events);
    out.take()
}

fn json_lines(toml: &str, events: impl FnOnce()) -> Vec<serde_json::Value> {
    run(toml, events)
        .lines()
        .map(|l| serde_json::from_str(l).expect("each line is valid JSON"))
        .collect()
}

fn request_span(trace: &str, span: &str) -> tracing::Span {
    tracing::error_span!(target: "oxbloom::trace", "http.request", trace_id = %trace, span_id = %span)
}

#[test]
fn json_line_inside_the_span_has_top_level_trace_id_and_span_id() {
    let lines = json_lines(JSON, || {
        let _g = request_span(T, S).entered();
        tracing::info!(target: "app", "inside");
    });
    assert_eq!(lines[0]["trace_id"], T);
    assert_eq!(lines[0]["span_id"], S);
}

#[test]
fn json_line_in_a_child_span_takes_the_ids_of_the_nearest_enclosing_span_that_carries_them() {
    let lines = json_lines(JSON, || {
        let _outer = request_span(T, S).entered();
        let _child = tracing::info_span!("child", n = 1).entered();
        tracing::info!(target: "app", "in child");
        let _inner = request_span("11111111111111111111111111111111", "2222222222222222").entered();
        let _deeper = tracing::info_span!("deeper").entered();
        tracing::info!(target: "app", "in inner");
    });
    assert_eq!(lines[0]["trace_id"], T);
    assert_eq!(lines[0]["span_id"], S);
    assert_eq!(lines[1]["trace_id"], "11111111111111111111111111111111");
    assert_eq!(lines[1]["span_id"], "2222222222222222");
}

#[test]
fn json_line_outside_a_span_has_neither_key() {
    let lines = json_lines(JSON, || {
        tracing::info!(target: "app", "outside");
        tracing::info!(target: "app", trace_id = "app", "with a field");
        let _g = tracing::info_span!("other", x = 1).entered();
        tracing::info!(target: "app", "in a span without ids");
    });
    assert!(lines[0].get("trace_id").is_none() && lines[0].get("span_id").is_none());
    assert_eq!(lines[1]["trace_id"], "app");
    assert!(lines[1].get("span_id").is_none());
    assert!(lines[2].get("trace_id").is_none() && lines[2].get("span_id").is_none());
}

#[test]
fn span_ids_win_over_an_event_field_of_the_same_name() {
    let lines = json_lines(JSON, || {
        let _g = request_span(T, S).entered();
        tracing::info!(target: "app", trace_id = "forged", span_id = "forged", "inside");
    });
    assert_eq!(lines[0]["trace_id"], T);
    assert_eq!(lines[0]["span_id"], S);
}

#[test]
fn the_keys_are_written_when_the_span_field_is_turned_off() {
    let toml = format!("{JSON}[logging.json.fields]\nspan = false\n");
    let lines = json_lines(&toml, || {
        let _g = request_span(T, S).entered();
        tracing::info!(target: "app", "inside");
    });
    assert!(lines[0].get("span").is_none());
    assert_eq!(lines[0]["trace_id"], T);
    assert_eq!(lines[0]["span_id"], S);
}

/// What the stock formatter prints for a span `http.request{trace_id, span_id}` (checked, not
/// configured; no formatter was added):
///
/// - Full: `<time>  INFO http.request{trace_id=<T> span_id=<S>}: app: inside`
/// - Compact: `<time>  INFO http.request: app: inside trace_id=<T> span_id=<S>` (span fields
///   follow the message, the span name has no braces).
/// - Pretty: `<time>  INFO app: inside`, then `at <file>:<line>` and
///   `in oxbloom::trace::http.request with trace_id: <T>, span_id: <S>` on following lines.
#[test]
fn full_compact_and_pretty_console_lines_show_both_ids() {
    for format in ["full", "compact", "pretty"] {
        let toml = format!("[logging.console]\nformat = \"{format}\"\ncolor = \"never\"");
        let text = run(&toml, || {
            let _g = request_span(T, S).entered();
            tracing::info!(target: "app", "inside");
        });
        assert!(text.contains(T) && text.contains(S), "{format}: {text}");
    }
}

#[test]
fn an_inner_span_with_only_one_id_recorded_falls_through_to_the_outer_ids() {
    let lines = json_lines(JSON, || {
        let _outer = request_span(T, S).entered();
        let inner = tracing::error_span!(
            target: "oxbloom::trace", "http.request",
            trace_id = "inner", span_id = tracing::field::Empty
        );
        let _inner = inner.entered();
        tracing::info!(target: "app", "inside");
    });
    assert_eq!(lines[0]["trace_id"], T);
    assert_eq!(lines[0]["span_id"], S);
}

#[test]
fn ids_recorded_later_on_an_empty_span_field_are_written() {
    let lines = json_lines(JSON, || {
        let span = tracing::error_span!(
            target: "oxbloom::trace", "http.request",
            trace_id = tracing::field::Empty, span_id = tracing::field::Empty
        );
        let _g = span.clone().entered();
        tracing::info!(target: "app", "before");
        span.record("trace_id", T);
        span.record("span_id", S);
        tracing::info!(target: "app", "after");
    });
    assert!(lines[0].get("trace_id").is_none() && lines[0].get("span_id").is_none());
    assert_eq!(lines[1]["trace_id"], T);
    assert_eq!(lines[1]["span_id"], S);
}

#[test]
fn a_non_string_span_value_is_skipped() {
    let lines = json_lines(JSON, || {
        let _outer = request_span(T, S).entered();
        let _inner = tracing::error_span!(
            target: "oxbloom::trace", "http.request", trace_id = 5, span_id = 6
        )
        .entered();
        tracing::info!(target: "app", "inside");
    });
    assert_eq!(lines[0]["trace_id"], T);
    assert_eq!(lines[0]["span_id"], S);
}

#[test]
fn a_hostile_span_value_still_gives_valid_json_that_round_trips() {
    let hostile = "a\"b\n{";
    let text = run(JSON, || {
        let _g = request_span(hostile, "x\ty").entered();
        tracing::info!(target: "app", "inside");
    });
    assert_eq!(text.lines().count(), 1, "{text}");
    let line: serde_json::Value = serde_json::from_str(text.trim_end()).unwrap();
    assert_eq!(line["trace_id"], hostile);
    assert_eq!(line["span_id"], "x\ty");
}

#[test]
fn a_field_renamed_to_trace_id_and_a_forged_event_field_lose_against_the_span() {
    let toml = format!("{JSON}[logging.json.names]\nlevel = \"trace_id\"\ntarget = \"span_id\"\n");
    let lines = json_lines(&toml, || {
        let _g = request_span(T, S).entered();
        tracing::info!(target: "app", trace_id = "forged", "inside");
    });
    assert_eq!(lines[0]["trace_id"], T);
    assert_eq!(lines[0]["span_id"], S);
    // Outside a span the renamed fields keep their own values.
    let lines = json_lines(&toml, || tracing::info!(target: "app", "outside"));
    assert_eq!(lines[0]["trace_id"], "info");
    assert_eq!(lines[0]["span_id"], "app");
}
