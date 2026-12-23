//! The trace context types: parsing, formatting, id generation and the task-local context.

use std::collections::HashSet;

use oxbloom_observability::{SpanId, TraceContext, TraceId, TraceParseError};

const VALID: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
const IDS: &str = "4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7";

#[test]
fn valid_version_00_header_is_parsed_and_round_trips() {
    let ctx = TraceContext::parse_traceparent(VALID).unwrap();
    assert_eq!(ctx.trace_id.to_string(), "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(ctx.span_id.to_string(), "00f067aa0ba902b7");
    assert_eq!(ctx.parent_span_id, None);
    assert!(ctx.sampled);
    assert_eq!(ctx.tracestate(), None);
    assert_eq!(ctx.traceparent(), VALID);
}

#[test]
fn flags_are_masked_to_the_two_defined_bits() {
    let flags = |hex: &str| TraceContext::parse_traceparent(&format!("00-{IDS}-{hex}")).unwrap();
    let all = flags("ff");
    assert!(all.sampled);
    assert!(all.traceparent().ends_with("-03"));
    let two = flags("02");
    assert!(!two.sampled);
    assert!(two.traceparent().ends_with("-02"));
    let none = flags("00");
    assert!(!none.sampled);
    assert!(none.traceparent().ends_with("-00"));
}

#[test]
fn higher_version_is_accepted_with_or_without_extra_fields() {
    for value in [
        format!("cc-{IDS}-01"),
        format!("cc-{IDS}-01-what-the-future-will-be-like"),
    ] {
        let ctx = TraceContext::parse_traceparent(&value).unwrap();
        assert_eq!(ctx.traceparent(), VALID);
    }
}

#[test]
fn higher_version_flags_are_masked_and_a_trailing_dash_alone_is_accepted() {
    let ctx = TraceContext::parse_traceparent(&format!("cc-{IDS}-ff")).unwrap();
    assert!(ctx.sampled);
    assert!(ctx.traceparent().ends_with("-03"));
    let value = format!("cc-{IDS}-01-");
    assert_eq!(value.len(), 56);
    assert_eq!(
        TraceContext::parse_traceparent(&value)
            .unwrap()
            .traceparent(),
        VALID
    );
}

#[test]
fn higher_version_without_a_dash_after_the_flags_is_invalid() {
    assert_eq!(
        TraceContext::parse_traceparent(&format!("cc-{IDS}-01x")),
        Err(TraceParseError::Format)
    );
}

/// Every invalid class with its expected error.
fn invalid_cases() -> Vec<(String, TraceParseError)> {
    let mut cases = vec![
        (format!("ff-{IDS}-01"), TraceParseError::Version),
        // Hex is lowercase only, so an uppercase version is a format error, even `FF`.
        (format!("CC-{IDS}-01"), TraceParseError::Format),
        (format!("FF-{IDS}-01"), TraceParseError::Format),
        (format!("0g-{IDS}-01"), TraceParseError::Format),
        (
            "cc-00000000000000000000000000000000-00f067aa0ba902b7-01".to_owned(),
            TraceParseError::ZeroId,
        ),
        (
            "00-4BF92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".to_owned(),
            TraceParseError::Format,
        ),
        (
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00F067aa0ba902b7-01".to_owned(),
            TraceParseError::Format,
        ),
        (
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01".to_owned(),
            TraceParseError::ZeroId,
        ),
        (
            "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01".to_owned(),
            TraceParseError::ZeroId,
        ),
        (VALID[..54].to_owned(), TraceParseError::Length),
        (format!("{VALID}0"), TraceParseError::Length),
        (format!("{VALID}-xx"), TraceParseError::Length),
        (
            "00-4bf92f3577b34da6a3ce929d0e0e473g-00f067aa0ba902b7-01".to_owned(),
            TraceParseError::Format,
        ),
        (
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902-b701".to_owned(),
            TraceParseError::Format,
        ),
        (
            "00-4bf92f3577b34da6a3ce929d0e0e473-600f067aa0ba902b7-01".to_owned(),
            TraceParseError::Format,
        ),
        (String::new(), TraceParseError::Length),
        (VALID.replace("a6a3", "a\n a3"), TraceParseError::Length),
        (VALID.replace("a6a3", "a\0a3"), TraceParseError::Format),
        (VALID.replace("a6a3", "a\na3"), TraceParseError::Format),
    ];
    cases.push(("x".repeat(513), TraceParseError::TooLong));
    cases
}

#[test]
fn every_invalid_class_is_rejected() {
    for (value, expected) in invalid_cases() {
        assert_eq!(
            TraceContext::parse_traceparent(&value),
            Err(expected),
            "value {value:?}"
        );
    }
}

#[test]
fn a_value_over_512_bytes_is_too_long_and_512_is_the_inclusive_bound() {
    let padded = |total: usize| {
        let mut value = format!("cc-{IDS}-01-");
        while value.len() < total {
            value.push('a');
        }
        value
    };
    assert!(TraceContext::parse_traceparent(&padded(512)).is_ok());
    assert_eq!(
        TraceContext::parse_traceparent(&padded(513)),
        Err(TraceParseError::TooLong)
    );
    assert_eq!(
        TraceContext::parse_traceparent(&padded(10 * 1024)),
        Err(TraceParseError::TooLong)
    );
}

#[test]
fn error_text_never_repeats_the_input() {
    for (value, _) in invalid_cases() {
        let text = TraceContext::parse_traceparent(&value)
            .unwrap_err()
            .to_string();
        if !value.is_empty() {
            assert!(!text.contains(&value), "{text}");
        }
        assert!(!text.contains("4bf92f"), "{text}");
    }
    for error in ["4BF92F3577B34DA6A3CE929D0E0E4736", "4bf92f"] {
        let text = error.parse::<TraceId>().unwrap_err().to_string();
        assert!(
            !text.contains("4bf92f") && !text.contains("4BF92F"),
            "{text}"
        );
    }
}

#[test]
fn ids_parse_and_display_as_lowercase_hex() {
    let trace: TraceId = "4bf92f3577b34da6a3ce929d0e0e4736".parse().unwrap();
    assert_eq!(trace.to_string(), "4bf92f3577b34da6a3ce929d0e0e4736");
    let span: SpanId = "00f067aa0ba902b7".parse().unwrap();
    assert_eq!(span.to_string(), "00f067aa0ba902b7");
    assert_eq!(
        "4BF92F3577B34DA6A3CE929D0E0E4736".parse::<TraceId>(),
        Err(TraceParseError::Format)
    );
    assert_eq!(
        "00F067AA0BA902B7".parse::<SpanId>(),
        Err(TraceParseError::Format)
    );
    assert_eq!(
        "0".repeat(32).parse::<TraceId>(),
        Err(TraceParseError::ZeroId)
    );
    assert_eq!(
        "0".repeat(16).parse::<SpanId>(),
        Err(TraceParseError::ZeroId)
    );
    assert_eq!("abc".parse::<TraceId>(), Err(TraceParseError::Length));
    assert_eq!(
        "00f067aa0ba902b".parse::<SpanId>(),
        Err(TraceParseError::Length)
    );
    assert_eq!(
        "00f067aa0ba902b7a".parse::<SpanId>(),
        Err(TraceParseError::Length)
    );
}

fn generate(count: usize) -> Vec<(TraceId, SpanId)> {
    (0..count)
        .map(|_| {
            let ctx = TraceContext::new_root();
            (ctx.trace_id, ctx.span_id)
        })
        .collect()
}

fn assert_distinct(ids: &[(TraceId, SpanId)]) {
    let traces: HashSet<_> = ids.iter().map(|(trace, _)| *trace).collect();
    let spans: HashSet<_> = ids.iter().map(|(_, span)| *span).collect();
    assert_eq!(traces.len(), ids.len());
    assert_eq!(spans.len(), ids.len());
    let zero_trace = "0".repeat(32);
    let zero_span = "0".repeat(16);
    for (trace, span) in ids {
        assert_ne!(trace.to_string(), zero_trace);
        assert_ne!(span.to_string(), zero_span);
    }
}

#[test]
fn generated_ids_are_never_zero_and_do_not_repeat() {
    assert_distinct(&generate(100_000));
    let handles: Vec<_> = (0..8)
        .map(|_| std::thread::spawn(|| generate(12_500)))
        .collect();
    let all: Vec<_> = handles
        .into_iter()
        .flat_map(|handle| handle.join().unwrap())
        .collect();
    assert_distinct(&all);
}

#[test]
fn child_keeps_the_trace_and_flags_and_gets_a_new_span() {
    let ctx = TraceContext::parse_traceparent(&format!("00-{IDS}-03")).unwrap();
    let child = ctx.child();
    assert_eq!(child.trace_id, ctx.trace_id);
    assert_eq!(child.parent_span_id, Some(ctx.span_id));
    assert_ne!(child.span_id, ctx.span_id);
    assert!(child.traceparent().ends_with("-03"));
}

#[tokio::test(flavor = "current_thread")]
async fn current_is_none_outside_a_scope_and_set_inside() {
    assert_eq!(TraceContext::current(), None);
    let ctx = TraceContext::new_root();
    let inside = ctx.clone().scope(async { TraceContext::current() }).await;
    assert_eq!(inside, Some(ctx));
    assert_eq!(TraceContext::current(), None);
}

#[tokio::test(flavor = "current_thread")]
async fn a_spawned_task_does_not_inherit_the_context_unless_scope_carries_it() {
    let ctx = TraceContext::new_root();
    let expected = ctx.clone();
    ctx.clone()
        .scope(async move {
            let plain = tokio::spawn(async { TraceContext::current() })
                .await
                .unwrap();
            assert_eq!(plain, None);
            let carried = tokio::spawn(ctx.clone().scope(async { TraceContext::current() }))
                .await
                .unwrap();
            assert_eq!(carried, Some(expected));
        })
        .await;
}

#[test]
fn debug_output_does_not_show_the_tracestate() {
    // The tracestate only exists through the crate-private reader, so this checks the shape
    // of the output of a context without one and the absence of the value text.
    let ctx = TraceContext::new_root();
    let text = format!("{ctx:?}");
    assert!(text.contains("tracestate_len: None"), "{text}");
    assert!(!text.contains("vendor="), "{text}");
}
