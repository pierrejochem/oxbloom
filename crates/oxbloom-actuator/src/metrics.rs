//! The `metrics` and `prometheus` endpoints: read the meters of a registry.

use std::sync::Arc;

use http::{HeaderValue, StatusCode, header};
use oxbloom_observability::{MeterRegistry, MeterView};
use oxbloom_web::{HttpError, HttpMethod, IntoResponse, Json, Request, Response, Route};
use serde_json::{Value, json};

/// The most `tag` query parameters one request may carry.
const MAX_TAGS: usize = 10;
/// The longest meter name, as in the registry.
const MAX_NAME: usize = 100;
/// The longest tag key and tag value that a filter may hold, in bytes.
const MAX_KEY: usize = 64;
const MAX_VALUE: usize = 128;
const PROMETHEUS_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

fn bad_request(detail: &str) -> HttpError {
    HttpError::new(StatusCode::BAD_REQUEST).detail(detail)
}

fn not_found() -> HttpError {
    HttpError::new(StatusCode::NOT_FOUND).detail("there is no such metric")
}

/// Whether `name` matches `[a-z][a-z0-9]*(\.[a-z][a-z0-9]*)*` and has at most 100 characters.
fn valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME
        && name.split('.').all(|part| {
            let mut chars = part.chars();
            chars.next().is_some_and(|c| c.is_ascii_lowercase())
                && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

/// Whether `key` matches `[a-z][a-z0-9_]*` and has at most 64 bytes.
fn valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    key.len() <= MAX_KEY
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Decodes `%XX` escapes and `+` as a space; `None` for a bad escape or invalid UTF-8.
fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = raw.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// The `tag=key:value` filters of the query, or the 400 for a malformed or excessive one.
///
/// Other parameters are ignored. The value is split at the first `:`.
#[allow(clippy::result_large_err)] // `HttpError` is the error type of handlers.
fn tag_filter(query: Option<&str>) -> Result<Vec<(String, String)>, HttpError> {
    let mut filter = Vec::new();
    for pair in query.unwrap_or("").split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key != "tag" && percent_decode(key).as_deref() != Some("tag") {
            continue;
        }
        if filter.len() == MAX_TAGS {
            return Err(bad_request("at most 10 tag parameters are allowed"));
        }
        let malformed = || bad_request("a tag must be key:value with a valid key and value");
        let value = percent_decode(value).ok_or_else(malformed)?;
        let (key, value) = value.split_once(':').ok_or_else(malformed)?;
        if !valid_key(key) || value.len() > MAX_VALUE {
            return Err(malformed());
        }
        filter.push((key.to_owned(), value.to_owned()));
    }
    Ok(filter)
}

/// A JSON number, or `null` for `NaN` and infinity, which JSON cannot hold.
fn number(value: f64) -> Value {
    if value.is_finite() {
        json!(value)
    } else {
        Value::Null
    }
}

fn view_json(view: &MeterView) -> Value {
    let measurements: Vec<Value> = view
        .measurements
        .iter()
        .map(|m| json!({"statistic": m.statistic, "value": number(m.value)}))
        .collect();
    let tags: Vec<Value> = view
        .available_tags
        .iter()
        .map(|(tag, values)| json!({"tag": tag, "values": values}))
        .collect();
    json!({
        "name": view.name,
        "description": view.description,
        "baseUnit": view.base_unit,
        "measurements": measurements,
        "availableTags": tags,
    })
}

fn describe(registry: &MeterRegistry, req: &Request) -> Response {
    let name = match req.param("name") {
        Some(name) if valid_name(name) => name,
        _ => return not_found().into_response(),
    };
    let filter = match tag_filter(req.query.as_deref()) {
        Ok(filter) => filter,
        Err(error) => return error.into_response(),
    };
    match registry.describe(name, &filter) {
        Some(view) => Json(view_json(&view)).into_response(),
        None => not_found().into_response(),
    }
}

/// The routes of the metrics and prometheus endpoints under `base`.
pub(crate) fn routes(
    base: &str,
    registry: &Arc<MeterRegistry>,
    metrics: bool,
    prometheus: bool,
) -> Vec<Route> {
    let mut routes = Vec::new();
    if metrics {
        let path = format!("{base}/metrics");
        let list = Arc::clone(registry);
        routes.push(Route::new(HttpMethod::Get, path.clone(), move |_| {
            let names = list.names();
            async move { Json(json!({ "names": names })) }
        }));
        let one = Arc::clone(registry);
        routes.push(Route::new(
            HttpMethod::Get,
            format!("{path}/{{name}}"),
            move |req: Request| {
                let response = describe(&one, &req);
                async move { response }
            },
        ));
    }
    if prometheus {
        let text = Arc::clone(registry);
        routes.push(Route::new(
            HttpMethod::Get,
            format!("{base}/prometheus"),
            move |_| {
                let mut response = text.render_prometheus().into_response();
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static(PROMETHEUS_TYPE),
                );
                async move { response }
            },
        ));
    }
    routes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_meter_name_rule() {
        for name in ["a", "http.server.requests", "a1.b2"] {
            assert!(valid_name(name), "{name}");
        }
        for name in [
            "",
            "A",
            "a..b",
            ".a",
            "a.",
            "1a",
            "a_b",
            "a-b",
            &"a".repeat(101),
        ] {
            assert!(!valid_name(name), "{name}");
        }
        assert!(valid_name(&"a".repeat(100)));
    }

    #[test]
    fn tag_values_decode_percent_escapes() {
        let filter = tag_filter(Some("tag=uri%3A%2Fa%20b&other=1")).unwrap();
        assert_eq!(filter, [("uri".to_owned(), "/a b".to_owned())]);
        assert!(tag_filter(Some("tag=a%zz:b")).is_err());
        assert!(tag_filter(Some("tag=%FF:b")).is_err());
    }
}
