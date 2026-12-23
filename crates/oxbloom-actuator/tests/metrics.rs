use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use oxbloom_actuator::{
    ActuatorController, ActuatorSettings, Availability, BuildInfo, HealthRunner, Info, Platform,
};
use oxbloom_config::Config;
use oxbloom_observability::{MeterRegistry, Tags};
use oxbloom_web::{App, Controller, HttpMethod, Request};
use serde_json::{Value, json};

fn app_with(settings: ActuatorSettings, registry: &Arc<MeterRegistry>) -> App {
    let controller = ActuatorController::new(
        settings,
        Arc::new(Availability::new()),
        Arc::new(HealthRunner::new(vec![], Duration::from_secs(1))),
        Arc::new(Info {
            build: BuildInfo::default(),
            platform: Platform::None,
            contributors: vec![],
        }),
    )
    .with_metrics(Arc::clone(registry));
    App::new().routes(Arc::new(controller).routes()).unwrap()
}

fn registry() -> Arc<MeterRegistry> {
    let registry = Arc::new(MeterRegistry::default());
    registry
        .counter("shop.orders", Tags::of([("status", "paid")]))
        .unwrap()
        .add(2);
    registry
        .counter("shop.orders", Tags::of([("status", "open")]))
        .unwrap()
        .add(5);
    registry.gauge("shop.level", Tags::none()).unwrap().set(7.0);
    registry
}

/// Sends a GET request; `target` may carry a query string.
async fn get(app: &App, target: &str) -> (u16, Option<String>, String) {
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, Some(query.to_owned())),
        None => (target, None),
    };
    let mut req = Request::new(HttpMethod::Get, path);
    req.query = query;
    let res = app.handle(req).await;
    let content_type = res
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned());
    (
        res.status().as_u16(),
        content_type,
        String::from_utf8(res.body().to_vec()).unwrap(),
    )
}

/// The `detail` of a problem answer. The framework also puts the request path in `instance`, so
/// the checks that nothing is echoed look at the text the endpoint wrote.
fn detail(body: &str) -> String {
    let json: Value = serde_json::from_str(body).unwrap();
    json["detail"].as_str().unwrap().to_owned()
}

fn app() -> App {
    app_with(ActuatorSettings::default(), &registry())
}

#[tokio::test]
async fn metrics_lists_sorted_names() {
    let (code, _, body) = get(&app(), "/actuator/metrics").await;
    assert_eq!(code, 200);
    let json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        json,
        json!({"names": ["oxbloom.metrics.dropped", "shop.level", "shop.orders"]})
    );
}

#[tokio::test]
async fn metric_by_name_has_spring_shaped_json() {
    let registry = registry();
    registry
        .describe_meter("shop.orders", "Orders taken.", Some("orders"))
        .unwrap();
    let app = app_with(ActuatorSettings::default(), &registry);
    let (code, _, body) = get(&app, "/actuator/metrics/shop.orders").await;
    assert_eq!(code, 200);
    let json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["name"], "shop.orders");
    assert_eq!(json["description"], "Orders taken.");
    assert_eq!(json["baseUnit"], "orders");
    assert_eq!(
        json["measurements"],
        json!([{"statistic": "COUNT", "value": 7.0}])
    );
    assert_eq!(
        json["availableTags"],
        json!([{"tag": "status", "values": ["open", "paid"]}])
    );
}

#[tokio::test]
async fn tag_filter_narrows_and_unknown_tag_match_is_404() {
    let app = app();
    let (code, _, body) = get(&app, "/actuator/metrics/shop.orders?tag=status:paid").await;
    assert_eq!(code, 200);
    let json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["measurements"][0]["value"], 2.0);
    assert_eq!(
        json["availableTags"],
        json!([{"tag": "status", "values": ["paid"]}])
    );
    // An unrelated parameter is ignored, a percent-encoded value is decoded.
    let (code, _, _) = get(&app, "/actuator/metrics/shop.orders?x=1&tag=status%3Apaid").await;
    assert_eq!(code, 200);
    let (code, _, body) = get(&app, "/actuator/metrics/shop.orders?tag=status:lost").await;
    assert_eq!(code, 404);
    assert!(!detail(&body).contains("lost"), "{body}");
}

#[tokio::test]
async fn tag_value_is_split_at_the_first_colon_only() {
    let registry = Arc::new(MeterRegistry::default());
    registry
        .counter("t.c", Tags::of([("url", "a:b")]))
        .unwrap()
        .add(1);
    let app = app_with(ActuatorSettings::default(), &registry);
    let (code, _, _) = get(&app, "/actuator/metrics/t.c?tag=url:a:b").await;
    assert_eq!(code, 200);
}

#[tokio::test]
async fn unknown_name_is_404() {
    let (code, _, body) = get(&app(), "/actuator/metrics/no.such.meter").await;
    assert_eq!(code, 404);
    assert!(!detail(&body).contains("no.such.meter"), "{body}");
}

#[tokio::test]
async fn name_of_10000_characters_is_404_without_a_lookup() {
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = registry();
    let seen = Arc::clone(&calls);
    registry
        .gauge_fn("probe.calls", Tags::none(), move || {
            seen.fetch_add(1, Ordering::SeqCst);
            1.0
        })
        .unwrap();
    let app = app_with(ActuatorSettings::default(), &registry);
    let long = "a".repeat(10_000);
    for name in [
        long.as_str(),
        "Upper",
        "a..b",
        "a.",
        ".a",
        "9a",
        "a_b",
        "a%20b",
    ] {
        let (code, _, body) = get(&app, &format!("/actuator/metrics/{name}")).await;
        assert_eq!(code, 404, "{name}");
        assert!(!detail(&body).contains(name), "{name}");
    }
    let (code, _, _) = get(&app, "/actuator/metrics/").await;
    assert_eq!(code, 404);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn describe_does_not_call_unrelated_gauge_functions() {
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = registry();
    let seen = Arc::clone(&calls);
    registry
        .gauge_fn("probe.calls", Tags::none(), move || {
            seen.fetch_add(1, Ordering::SeqCst);
            1.0
        })
        .unwrap();
    let app = app_with(ActuatorSettings::default(), &registry);
    let (code, _, _) = get(&app, "/actuator/metrics/shop.orders").await;
    assert_eq!(code, 200);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let (code, _, _) = get(&app, "/actuator/metrics/probe.calls").await;
    assert_eq!(code, 200);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn non_finite_gauge_is_null() {
    let registry = Arc::new(MeterRegistry::default());
    registry
        .gauge_fn("odd.value", Tags::none(), || f64::NAN)
        .unwrap();
    registry
        .gauge_fn("inf.value", Tags::none(), || f64::INFINITY)
        .unwrap();
    let app = app_with(ActuatorSettings::default(), &registry);
    for name in ["odd.value", "inf.value"] {
        let (code, _, body) = get(&app, &format!("/actuator/metrics/{name}")).await;
        assert_eq!(code, 200);
        let json: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            json["measurements"],
            json!([{"statistic": "VALUE", "value": null}])
        );
    }
}

#[tokio::test]
async fn more_than_10_tag_parameters_is_400() {
    let app = app();
    let ten = ["tag=status:paid"; 10].join("&");
    let (code, _, _) = get(&app, &format!("/actuator/metrics/shop.orders?{ten}")).await;
    assert_eq!(code, 200);
    let eleven = ["tag=status:paid"; 11].join("&");
    let (code, _, body) = get(&app, &format!("/actuator/metrics/shop.orders?{eleven}")).await;
    assert_eq!(code, 400);
    assert!(!detail(&body).contains("paid"), "{body}");
}

#[tokio::test]
async fn malformed_tag_is_400() {
    let app = app();
    let long_key = format!("tag={}:v", "k".repeat(65));
    let long_value = format!("tag=status:{}", "v".repeat(129));
    let ok_value = format!("tag=status:{}", "v".repeat(128));
    let bad = [
        "tag=nocolon",
        "tag=:value",
        "tag=Status:paid",
        "tag=1a:paid",
        "tag=a-b:paid",
        "tag=",
        long_key.as_str(),
        long_value.as_str(),
    ];
    for query in bad {
        let (code, _, body) = get(&app, &format!("/actuator/metrics/shop.orders?{query}")).await;
        assert_eq!(code, 400, "{query}");
        let text = detail(&body);
        assert!(
            !text.contains("nocolon") && !text.contains("vvvv"),
            "{body}"
        );
    }
    // A value of exactly 128 bytes is allowed; it simply matches nothing.
    let (code, _, _) = get(&app, &format!("/actuator/metrics/shop.orders?{ok_value}")).await;
    assert_eq!(code, 404);
}

#[tokio::test]
async fn prometheus_has_the_content_type_and_parses() {
    let (code, content_type, body) = get(&app(), "/actuator/prometheus").await;
    assert_eq!(code, 200);
    assert_eq!(
        content_type.as_deref(),
        Some("text/plain; version=0.0.4; charset=utf-8")
    );
    let samples = parse_exposition(&body);
    let paid = samples
        .iter()
        .find(|s| s.name == "shop_orders_total" && s.label("status") == Some("paid"))
        .expect("the paid counter");
    assert_eq!(paid.value, 2.0);
    assert!(samples.iter().any(|s| s.name == "shop_level"));
}

#[tokio::test]
async fn endpoints_follow_the_enabled_flags() {
    let registry = registry();
    let settings =
        |toml: &str| ActuatorSettings::from_config(&Config::from_str(toml).unwrap()).unwrap();
    let off = app_with(
        settings("[management.endpoint.metrics]\nenabled = false"),
        &registry,
    );
    assert_eq!(get(&off, "/actuator/metrics").await.0, 404);
    assert_eq!(get(&off, "/actuator/metrics/shop.orders").await.0, 404);
    assert_eq!(get(&off, "/actuator/prometheus").await.0, 200);
    let off = app_with(
        settings("[management.endpoint.prometheus]\nenabled = false"),
        &registry,
    );
    assert_eq!(get(&off, "/actuator/prometheus").await.0, 404);
    assert_eq!(get(&off, "/actuator/metrics").await.0, 200);
    assert_eq!(get(&off, "/actuator/metrics/shop.orders").await.0, 200);
}

#[test]
fn settings_accept_the_new_endpoint_ids_and_still_reject_unknown_ones() {
    let config = Config::from_str(
        "[management.endpoint.metrics]\nenabled = false\n[management.endpoint.prometheus]\nenabled = false",
    )
    .unwrap();
    let settings = ActuatorSettings::from_config(&config).unwrap();
    assert!(!settings.metrics_enabled && !settings.prometheus_enabled);
    let defaults = ActuatorSettings::default();
    assert!(defaults.metrics_enabled && defaults.prometheus_enabled);
    let config = Config::from_str("[management.endpoint.nonsense]\nenabled = false").unwrap();
    let error = ActuatorSettings::from_config(&config)
        .unwrap_err()
        .to_string();
    assert!(error.contains("nonsense"), "{error}");
    assert!(
        error.contains("prometheus") && error.contains("metrics"),
        "{error}"
    );
}

#[test]
fn settings_leave_the_management_metrics_section_to_the_metrics_settings() {
    let config = Config::from_str(
        "[management.metrics]\nmax-series = 5\nbogus = 1\n[management.metrics.timer]\nbuckets = [1]",
    )
    .unwrap();
    assert_eq!(
        ActuatorSettings::from_config(&config).unwrap(),
        ActuatorSettings::default()
    );
}

// A small parser for the Prometheus text format 0.0.4.

#[derive(Debug)]
struct Sample {
    name: String,
    labels: Vec<(String, String)>,
    value: f64,
}

impl Sample {
    fn label(&self, key: &str) -> Option<&str> {
        self.labels
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

fn parse_exposition(text: &str) -> Vec<Sample> {
    assert!(
        text.is_empty() || text.ends_with('\n'),
        "no final line feed"
    );
    let mut samples = Vec::new();
    let mut helps = HashSet::new();
    let mut types = HashSet::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# HELP ") {
            let name = rest.split(' ').next().unwrap();
            assert!(helps.insert(name.to_owned()), "HELP twice for {name}");
        } else if let Some(rest) = line.strip_prefix("# TYPE ") {
            let (name, kind) = rest.split_once(' ').expect("TYPE needs a kind");
            assert!(["counter", "gauge", "histogram"].contains(&kind), "{line}");
            assert!(types.insert(name.to_owned()), "TYPE twice for {name}");
        } else {
            assert!(!line.starts_with('#'), "unknown comment {line:?}");
            samples.push(parse_sample(line));
        }
    }
    samples
}

fn parse_sample(line: &str) -> Sample {
    let name_end = line
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
        .unwrap_or(line.len());
    let mut rest = &line[name_end..];
    let mut labels = Vec::new();
    if let Some(after) = rest.strip_prefix('{') {
        rest = after;
        while !rest.starts_with('}') {
            let eq = rest.find('=').expect("label needs =");
            let key = rest[..eq].to_owned();
            rest = rest[eq + 1..]
                .strip_prefix('"')
                .expect("quoted label value");
            let mut value = String::new();
            let mut chars = rest.char_indices();
            let end = loop {
                match chars.next().expect("unterminated label value") {
                    (i, '"') => break i,
                    (_, '\\') => match chars.next() {
                        Some((_, 'n')) => value.push('\n'),
                        Some((_, c @ ('\\' | '"'))) => value.push(c),
                        other => panic!("bad escape {other:?} in {line:?}"),
                    },
                    (_, c) => value.push(c),
                }
            };
            labels.push((key, value));
            rest = &rest[end + 1..];
            rest = rest.strip_prefix(',').unwrap_or(rest);
        }
        rest = &rest[1..];
    }
    let value = rest.strip_prefix(' ').expect("space before the value");
    let value = match value {
        "+Inf" => f64::INFINITY,
        "-Inf" => f64::NEG_INFINITY,
        "NaN" => f64::NAN,
        other => other
            .parse()
            .unwrap_or_else(|_| panic!("bad value in {line:?}")),
    };
    Sample {
        name: line[..name_end].to_owned(),
        labels,
        value,
    }
}
