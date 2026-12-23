//! `MetricsAutoConfiguration`: the registry, the request timer filter, the `process.uptime`
//! gauge and the actuator metrics endpoints, run in process through `TestApp` and
//! `ContextRunner`, with the security chain for the authentication checks.
//!
//! Boot's dev-dependency on `oxbloom-test` turns `web`, `security` and `ssl` on for every test
//! build, so the case without `security` (the `warn` event) is tested in
//! `crates/oxbloom-test/tests/metrics_open.rs`, which runs boot without `security`.

use std::sync::Arc;

use jsonwebtoken::{EncodingKey, Header, encode};
use oxbloom_actuator::ActuatorController;
use oxbloom_boot::{
    ActuatorAutoConfiguration, AutoConfiguration, MetricsAutoConfiguration, StartupPhase,
};
use oxbloom_config::ConfigError;
use oxbloom_observability::{MeterRegistry, MetricsFilter, MetricsSettings, Tags};
use oxbloom_security::Algorithm;
use oxbloom_test::{ContextRunner, TestApp};
use oxbloom_web::{Controller, Filter, HttpMethod, Route};
use serde_json::Value;

const SECRET: &str = "an-example-secret-of-32-bytes!!!";

/// The three metrics endpoints under the default base path.
const ENDPOINTS: [&str; 3] = [
    "/actuator/metrics",
    "/actuator/metrics/process.uptime",
    "/actuator/prometheus",
];

fn jwt_section() -> String {
    format!("[security.jwt]\nalgorithms = [\"HS256\"]\nsecret = \"{SECRET}\"\n")
}

fn token() -> String {
    let exp = jsonwebtoken::get_current_timestamp() + 300;
    encode(
        &Header::new(Algorithm::HS256),
        &serde_json::json!({ "sub": "alice", "exp": exp }),
        &EncodingKey::from_secret(SECRET.as_bytes()).unwrap(),
    )
    .unwrap()
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
}

/// The web slice with the actuator, metrics, the application controller `Ping` and no
/// security chain.
fn web() -> TestApp {
    TestApp::web()
        .auto_configuration::<MetricsAutoConfiguration>()
        .auto_configuration::<ActuatorAutoConfiguration>()
        .configure(ping)
}

/// The secured slice (default chain: everything needs authentication) with the actuator,
/// metrics and `Ping`.
fn secured() -> TestApp {
    TestApp::secured()
        .auto_configuration::<MetricsAutoConfiguration>()
        .auto_configuration::<ActuatorAutoConfiguration>()
        .configure(ping)
}

/// The same groups for `ContextRunner`, which builds the container without a server.
fn runner() -> ContextRunner {
    ContextRunner::new()
        .auto_configuration::<MetricsAutoConfiguration>()
        .auto_configuration::<ActuatorAutoConfiguration>()
        .configure(ping)
}

/// The application's own controller: the actuator joins a web application, it never makes one.
struct Ping;
impl Controller for Ping {
    fn routes(self: Arc<Self>) -> Vec<Route> {
        vec![
            Route::new(HttpMethod::Get, "/ping", |_| async { "pong" }),
            Route::new(HttpMethod::Get, "/users/{id}", |_| async { "user" }),
        ]
    }
}

fn ping(b: oxbloom_di::ContainerBuilder) -> oxbloom_di::ContainerBuilder {
    b.instance(Ping)
        .provides(|c: Arc<Ping>| -> Arc<dyn Controller> { c })
}

#[tokio::test]
async fn registry_filter_and_endpoints_are_registered_by_default() {
    runner()
        .run(|view| {
            assert!(view.contains::<MetricsSettings>());
            assert!(view.contains::<MeterRegistry>());
            assert!(view.contains::<MetricsFilter>());
            // The only `dyn Filter` of this run is the metrics filter.
            assert!(view.contains::<dyn Filter>());
            assert!(view.contains::<ActuatorController>());
        })
        .await;

    let app = web().start().await;
    for path in ENDPOINTS {
        let res = app.client().get(path).send().await;
        assert_eq!(res.status(), 200, "{path}");
    }
    let names = json(&app.client().get("/actuator/metrics").send().await.text());
    let names: Vec<&str> = names["names"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap())
        .collect();
    assert!(names.contains(&"process.uptime"), "{names:?}");
    assert!(names.contains(&"http.server.requests.active"), "{names:?}");
    app.stop().await;

    // The filter has no condition on a controller: it is registered without the actuator.
    ContextRunner::new()
        .auto_configuration::<MetricsAutoConfiguration>()
        .run(|view| {
            assert!(view.contains::<MeterRegistry>());
            assert!(view.contains::<MetricsFilter>());
        })
        .await;

    // `http-server.enabled = false` keeps the registry and drops the filter.
    runner()
        .config_str("[management.metrics.http-server]\nenabled = false\n")
        .run(|view| {
            assert!(view.contains::<MeterRegistry>());
            assert!(!view.contains::<MetricsFilter>());
            assert!(!view.contains::<dyn Filter>());
        })
        .await;
}

#[tokio::test]
async fn disabled_by_management_metrics_enabled_false_and_by_endpoints_enabled_false() {
    for toml in [
        "[management.metrics]\nenabled = false\n",
        "[management.endpoints]\nenabled = false\n",
    ] {
        runner()
            .config_str(toml)
            .run(|view| {
                assert!(!view.contains::<MetricsSettings>());
                assert!(!view.contains::<MeterRegistry>());
                assert!(!view.contains::<MetricsFilter>());
            })
            .await;
    }

    // With metrics off the actuator still serves health, and the metrics paths are 404.
    let app = web()
        .config_str("[management.metrics]\nenabled = false\n")
        .start()
        .await;
    assert_eq!(
        app.client().get("/actuator/health").send().await.status(),
        200
    );
    for path in ENDPOINTS {
        let res = app.client().get(path).send().await;
        assert_eq!(res.status(), 404, "{path}");
    }
    app.stop().await;
}

#[tokio::test]
async fn an_application_registry_is_used_instead() {
    let own = MeterRegistry::new(MetricsSettings::default());
    own.counter("app.own", Tags::none()).unwrap().increment();
    runner()
        .configure(move |b| b.instance(own))
        .run(|view| {
            let registry = view.get::<MeterRegistry>().unwrap();
            assert!(registry.names().contains(&"app.own".to_owned()));
            // The uptime gauge and the filter use the application's registry.
            assert!(registry.describe("process.uptime", &[]).is_some());
            assert!(
                registry
                    .describe("http.server.requests.active", &[])
                    .is_some()
            );
            let report = view.conditions().to_string();
            assert!(report.contains("on_missing_bean"), "{report}");
        })
        .await;
}

#[tokio::test]
async fn bad_key_and_bad_value_fail_the_build_with_the_config_error() {
    // An unknown key: the error names its section and the key, never a value.
    let error = web()
        .config_str("[management.metrics]\nbogus = 1\n")
        .start_failing()
        .await;
    assert_eq!(error.phase(), StartupPhase::Container);
    let text = error
        .find_cause::<ConfigError>()
        .expect("a ConfigError cause")
        .to_string();
    assert!(text.contains("`management.metrics`"), "{text}");
    assert!(text.contains("`bogus`"), "{text}");

    // A bad value: the error names the full key.
    for (toml, key) in [
        (
            "[management.metrics]\nmax-series = 0\n",
            "management.metrics.max-series",
        ),
        (
            "[management.metrics.timer]\nbuckets = [1, 0.5]\n",
            "management.metrics.timer.buckets",
        ),
    ] {
        let error = web().config_str(toml).start_failing().await;
        assert_eq!(error.phase(), StartupPhase::Container, "{toml}");
        let cause = error
            .find_cause::<ConfigError>()
            .expect("a ConfigError cause");
        let text = cause.to_string();
        assert!(text.contains(key), "{key}: {text}");
    }
}

#[tokio::test]
async fn conditions_report_names_the_skip_reason() {
    for (toml, key) in [
        (
            "[management.metrics]\nenabled = false\n",
            "management.metrics.enabled",
        ),
        (
            "[management.endpoints]\nenabled = false\n",
            "management.endpoints.enabled",
        ),
    ] {
        let key = key.to_owned();
        runner()
            .config_str(toml)
            .run(move |view| {
                // One record per condition; the failing one names its key.
                let report = view.conditions().to_string();
                let record = view
                    .conditions()
                    .records()
                    .iter()
                    .find(|r| r.registration().contains("MetricsAutoConfiguration") && !r.matched())
                    .unwrap_or_else(|| panic!("no skip of the metrics group: {report}"));
                assert!(record.reason().contains(&key), "{}", record.reason());
            })
            .await;
    }

    // The filter's own condition names its key.
    runner()
        .config_str("[management.metrics.http-server]\nenabled = false\n")
        .run(|view| {
            let report = view.conditions().to_string();
            let (_, skipped) = report.split_once("Skipped:").unwrap();
            assert!(
                skipped.contains("management.metrics.http-server.enabled"),
                "{report}"
            );
        })
        .await;
}

#[test]
fn property_metadata_lists_every_key() {
    let metadata = MetricsAutoConfiguration::properties();
    let keys: Vec<_> = metadata.iter().map(|p| p.key).collect();
    assert_eq!(
        keys,
        [
            "management.metrics.enabled",
            "management.metrics.max-meters",
            "management.metrics.max-series",
            "management.metrics.timer.buckets",
            "management.metrics.http-server.enabled",
        ]
    );
    for ((key, kind, default, description), p) in MetricsSettings::PROPERTIES.iter().zip(metadata) {
        assert_eq!(p.key, *key);
        assert_eq!(p.type_name, *kind);
        assert_eq!(p.default, Some(*default));
        assert_eq!(p.description, *description);
    }
    // The application's metadata lists them too.
    let listed = oxbloom_boot::OxbloomApplication::builder()
        .auto_configuration::<MetricsAutoConfiguration>()
        .property_metadata()
        .iter()
        .filter(|p| p.key.starts_with("management.metrics."))
        .count();
    assert_eq!(listed, 5);
}

#[tokio::test]
async fn process_uptime_is_exported() {
    let app = web().start().await;
    let res = app.client().get("/actuator/prometheus").send().await;
    assert_eq!(res.status(), 200);
    let text = res.text();
    assert!(text.contains("# TYPE process_uptime gauge"), "{text}");
    let line = text
        .lines()
        .find(|l| l.starts_with("process_uptime "))
        .unwrap_or_else(|| panic!("no uptime sample: {text}"));
    let seconds: f64 = line["process_uptime ".len()..].trim().parse().unwrap();
    assert!((0.0..3600.0).contains(&seconds), "{line}");

    let view = json(
        &app.client()
            .get("/actuator/metrics/process.uptime")
            .send()
            .await
            .text(),
    );
    assert_eq!(view["name"], "process.uptime");
    assert_eq!(view["baseUnit"], "seconds");
    app.stop().await;
}

#[tokio::test]
async fn a_request_shows_up_in_prometheus_output_end_to_end() {
    let app = web().start().await;
    assert_eq!(app.client().get("/ping").send().await.status(), 200);
    assert_eq!(app.client().get("/users/42").send().await.status(), 200);
    assert_eq!(app.client().get("/users/43").send().await.status(), 200);
    let res = app.client().get("/actuator/prometheus").send().await;
    assert_eq!(res.status(), 200);
    assert_eq!(
        res.header("content-type"),
        Some("text/plain; version=0.0.4; charset=utf-8")
    );
    let text = res.text();
    let count = |uri: &str| -> Option<f64> {
        text.lines()
            .find(|l| {
                l.starts_with("http_server_requests_seconds_count{")
                    && l.contains(&format!("uri=\"{uri}\""))
                    && l.contains("method=\"GET\"")
                    && l.contains("status=\"200\"")
            })
            .map(|l| l.rsplit(' ').next().unwrap().parse().unwrap())
    };
    assert_eq!(count("/ping"), Some(1.0), "{text}");
    // The route pattern is the tag, never the raw path.
    assert_eq!(count("/users/{id}"), Some(2.0), "{text}");
    assert!(!text.contains("/users/42"), "{text}");
    app.stop().await;
}

#[tokio::test]
async fn endpoints_need_authentication_with_the_default_chain() {
    let app = secured().config_str(jwt_section()).start().await;
    for path in ENDPOINTS {
        let status = app.client().get(path).send().await.status();
        assert!(status == 401 || status == 403, "{path}: {status}");
    }
    let bearer = format!("Bearer {}", token());
    for path in ENDPOINTS {
        let res = app
            .client()
            .get(path)
            .header("authorization", bearer.as_str())
            .send()
            .await;
        assert_eq!(res.status(), 200, "{path}");
    }
    app.stop().await;
}

#[tokio::test]
async fn a_routed_request_behind_the_security_chain_is_tagged_with_its_pattern() {
    // The metrics filter is outside the security chain, so the router's pattern reaches it
    // for a request that passed authentication.
    let app = secured().config_str(jwt_section()).start().await;
    let bearer = format!("Bearer {}", token());
    let res = app
        .client()
        .get("/ping")
        .header("authorization", bearer.as_str())
        .send()
        .await;
    assert_eq!(res.status(), 200);
    let res = app
        .client()
        .get("/actuator/prometheus")
        .header("authorization", bearer.as_str())
        .send()
        .await;
    assert_eq!(res.status(), 200);
    let text = res.text();
    assert!(text.contains("uri=\"/ping\""), "{text}");
    app.stop().await;
}

#[tokio::test]
async fn public_health_does_not_open_metrics() {
    let toml = format!(
        "{}[management.endpoints.health]\npublic = true\n",
        jwt_section()
    );
    let app = secured().config_str(toml).start().await;
    assert_eq!(
        app.client().get("/actuator/health").send().await.status(),
        200
    );
    for path in ENDPOINTS {
        let status = app.client().get(path).send().await.status();
        assert!(status == 401 || status == 403, "{path}: {status}");
    }
    // A path that only looks like health below metrics stays protected as well.
    let status = app
        .client()
        .get("/actuator/metrics/health")
        .send()
        .await
        .status();
    assert!(status == 401 || status == 403, "{status}");
    app.stop().await;
}
