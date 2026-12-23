//! The OTLP/JSON body of a batch of finished spans.
//!
//! The body is built from `Serialize` structs, never by joining strings, so every text is
//! escaped by `serde_json`. Ids are lowercase hexadecimal, times are decimal strings (OTLP/JSON
//! writes 64-bit numbers as strings), and the span kind is 2 (server).

use serde::Serialize;

use crate::FinishedSpan;

/// The OTLP span kind `SERVER`.
const KIND_SERVER: u8 = 2;
/// The OTLP status code `ERROR`.
const STATUS_ERROR: u8 = 2;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Body<'a> {
    resource_spans: [ResourceSpans<'a>; 1],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ResourceSpans<'a> {
    resource: Resource<'a>,
    scope_spans: [ScopeSpans<'a>; 1],
}

#[derive(Serialize)]
struct Resource<'a> {
    attributes: [KeyValue<'a>; 1],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScopeSpans<'a> {
    scope: Scope,
    spans: Vec<Span<'a>>,
}

#[derive(Serialize)]
struct Scope {
    name: &'static str,
    version: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Span<'a> {
    trace_id: String,
    span_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_span_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace_state: Option<&'a str>,
    name: &'static str,
    kind: u8,
    start_time_unix_nano: String,
    end_time_unix_nano: String,
    attributes: Vec<KeyValue<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<Status>,
}

#[derive(Serialize)]
struct Status {
    code: u8,
}

#[derive(Serialize)]
struct KeyValue<'a> {
    key: &'static str,
    value: AnyValue<'a>,
}

// The variant names are the OTLP/JSON field names (`stringValue`, `intValue`, `boolValue`).
#[allow(clippy::enum_variant_names)]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum AnyValue<'a> {
    StringValue(&'a str),
    IntValue(String),
    BoolValue(bool),
}

/// Encodes `spans` as the JSON body of one OTLP export request: one resource with the attribute
/// `service.name`, one scope and the spans.
///
/// An end time before the start time is written as the start time.
// The exporter that calls this arrives with the next task of the slice.
#[allow(dead_code)]
pub(crate) fn encode_batch(
    service_name: &str,
    spans: &[FinishedSpan],
) -> Result<Vec<u8>, serde_json::Error> {
    let body = Body {
        resource_spans: [ResourceSpans {
            resource: Resource {
                attributes: [KeyValue {
                    key: "service.name",
                    value: AnyValue::StringValue(service_name),
                }],
            },
            scope_spans: [ScopeSpans {
                scope: Scope {
                    name: "oxbloom-observability",
                    version: env!("CARGO_PKG_VERSION"),
                },
                spans: spans.iter().map(encode_span).collect(),
            }],
        }],
    };
    serde_json::to_vec(&body)
}

fn encode_span(span: &FinishedSpan) -> Span<'_> {
    let mut attributes = Vec::with_capacity(4);
    attributes.push(KeyValue {
        key: "http.request.method",
        value: AnyValue::StringValue(span.method),
    });
    if let Some(route) = &span.route {
        attributes.push(KeyValue {
            key: "http.route",
            value: AnyValue::StringValue(route),
        });
    }
    if let Some(status) = span.status {
        attributes.push(KeyValue {
            key: "http.response.status_code",
            value: AnyValue::IntValue(status.to_string()),
        });
    }
    if span.dropped {
        attributes.push(KeyValue {
            key: "oxbloom.dropped",
            value: AnyValue::BoolValue(true),
        });
    }
    let end = span.end_unix_nanos.max(span.start_unix_nanos);
    Span {
        trace_id: span.trace_id.to_string(),
        span_id: span.span_id.to_string(),
        parent_span_id: span.parent_span_id.map(|id| id.to_string()),
        trace_state: span.tracestate.as_deref(),
        name: "http.request",
        kind: KIND_SERVER,
        start_time_unix_nano: span.start_unix_nanos.to_string(),
        end_time_unix_nano: end.to_string(),
        attributes,
        status: span
            .status
            .filter(|status| (500..=599).contains(status))
            .map(|_| Status { code: STATUS_ERROR }),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};

    use super::encode_batch;
    use crate::{FinishedSpan, SpanId, TraceContext, TraceId};

    const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
    const SPAN: &str = "b7ad6b7169203331";
    const PARENT: &str = "00f067aa0ba902b7";

    fn span(start: u64, end: u64) -> FinishedSpan {
        let mut ctx = TraceContext::new_root().child();
        ctx.trace_id = TRACE.parse::<TraceId>().unwrap();
        ctx.span_id = SPAN.parse::<SpanId>().unwrap();
        ctx.parent_span_id = Some(PARENT.parse::<SpanId>().unwrap());
        FinishedSpan::new(&ctx, start, end, Some("/users/{id}"), Some(200), "GET")
    }

    fn body(service: &str, spans: &[FinishedSpan]) -> Value {
        serde_json::from_slice(&encode_batch(service, spans).unwrap()).unwrap()
    }

    fn first_span(value: &Value) -> &Value {
        &value["resourceSpans"][0]["scopeSpans"][0]["spans"][0]
    }

    fn attr<'a>(span: &'a Value, key: &str) -> Option<&'a Value> {
        span["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["key"] == key)
            .map(|a| &a["value"])
    }

    #[test]
    fn one_span_maps_every_field() {
        let mut one = span(1_700_000_000_000_000_000, 1_700_000_000_000_000_042);
        one.tracestate = Some(Arc::from("k=v"));
        assert_eq!(
            body("shop", &[one]),
            json!({"resourceSpans": [{
                "resource": {"attributes": [
                    {"key": "service.name", "value": {"stringValue": "shop"}}
                ]},
                "scopeSpans": [{
                    "scope": {
                        "name": "oxbloom-observability",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "spans": [{
                        "traceId": TRACE,
                        "spanId": SPAN,
                        "parentSpanId": PARENT,
                        "traceState": "k=v",
                        "name": "http.request",
                        "kind": 2,
                        "startTimeUnixNano": "1700000000000000000",
                        "endTimeUnixNano": "1700000000000000042",
                        "attributes": [
                            {"key": "http.request.method", "value": {"stringValue": "GET"}},
                            {"key": "http.route", "value": {"stringValue": "/users/{id}"}},
                            {"key": "http.response.status_code",
                             "value": {"intValue": "200"}}
                        ]
                    }]
                }]
            }]})
        );
    }

    #[test]
    fn root_span_has_no_parent_span_id_and_no_trace_state() {
        let mut root = span(1, 2);
        root.parent_span_id = None;
        let value = body("shop", &[root]);
        let encoded = first_span(&value).as_object().unwrap();
        assert!(!encoded.contains_key("parentSpanId"));
        assert!(!encoded.contains_key("traceState"));
    }

    #[test]
    fn no_route_means_no_http_route_attribute() {
        let mut one = span(1, 2);
        one.route = None;
        let value = body("shop", &[one]);
        assert!(attr(first_span(&value), "http.route").is_none());
        assert!(attr(first_span(&value), "http.request.method").is_some());
    }

    #[test]
    fn status_5xx_sets_error_and_other_statuses_leave_it_unset() {
        for (status, error) in [
            (500, true),
            (599, true),
            (200, false),
            (404, false),
            (499, false),
            (600, false),
        ] {
            let mut one = span(1, 2);
            one.status = Some(status);
            let value = body("shop", &[one]);
            let encoded = first_span(&value);
            if error {
                assert_eq!(encoded["status"], json!({"code": 2}), "{status}");
            } else {
                assert!(encoded.get("status").is_none(), "{status}");
            }
        }
    }

    #[test]
    fn dropped_span_has_the_flag_and_no_status_code() {
        let mut one = span(1, 2);
        one.status = None;
        one.dropped = true;
        let value = body("shop", &[one]);
        let encoded = first_span(&value);
        assert_eq!(
            attr(encoded, "oxbloom.dropped"),
            Some(&json!({"boolValue": true}))
        );
        assert!(attr(encoded, "http.response.status_code").is_none());
        assert!(encoded.get("status").is_none());
    }

    #[test]
    fn end_is_never_before_start() {
        let value = body("shop", &[span(500, 100)]);
        let encoded = first_span(&value);
        assert_eq!(encoded["startTimeUnixNano"], "500");
        assert_eq!(encoded["endTimeUnixNano"], "500");
    }

    #[test]
    fn body_is_valid_json_for_any_service_name_and_tracestate() {
        let mut texts: Vec<String> = vec![
            "\"quoted\"".into(),
            "back\\slash".into(),
            "\u{2028}\u{2029}".into(),
            "é漢🙂".into(),
            "x".repeat(512),
        ];
        texts.extend(('\u{0}'..='\u{1f}').map(|c| format!("a{c}b")));
        for text in texts {
            let mut one = span(1, 2);
            one.tracestate = Some(Arc::from(text.as_str()));
            let value = body(&text, &[one]);
            let resource = &value["resourceSpans"][0]["resource"]["attributes"][0];
            assert_eq!(resource["value"]["stringValue"], text.as_str());
            assert_eq!(first_span(&value)["traceState"], text.as_str());
        }
    }

    #[test]
    fn several_spans_share_one_resource_and_scope() {
        let value = body("shop", &[span(1, 2), span(3, 4), span(5, 6)]);
        assert_eq!(value["resourceSpans"].as_array().unwrap().len(), 1);
        let scopes = value["resourceSpans"][0]["scopeSpans"].as_array().unwrap();
        assert_eq!(scopes.len(), 1);
        assert_eq!(scopes[0]["spans"].as_array().unwrap().len(), 3);
        assert_eq!(scopes[0]["spans"][2]["startTimeUnixNano"], "5");
    }
}
