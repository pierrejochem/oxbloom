//! `TracingAutoConfiguration`: the filter that gives every request a W3C trace context, run in
//! process through `TestApp` and `ContextRunner`, with the default security chain so the
//! context has to reach a handler behind authentication.

use std::sync::Arc;

use jsonwebtoken::{EncodingKey, Header, encode};
use oxbloom_boot::{AutoConfiguration, StartupPhase, TracingAutoConfiguration};
use oxbloom_config::ConfigError;
use oxbloom_observability::{TraceContext, TracingFilter, TracingSettings};
use oxbloom_security::Algorithm;
use oxbloom_test::{ContextRunner, RunningApp, TestApp};
use oxbloom_web::{Controller, Filter, HttpMethod, Route};

const SECRET: &str = "an-example-secret-of-32-bytes!!!";
const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

fn jwt_section() -> String {
    format!("[security.jwt]\nalgorithms = [\"HS256\"]\nsecret = \"{SECRET}\"\n")
}

fn bearer() -> String {
    let exp = jsonwebtoken::get_current_timestamp() + 300;
    let token = encode(
        &Header::new(Algorithm::HS256),
        &serde_json::json!({ "sub": "alice", "exp": exp }),
        &EncodingKey::from_secret(SECRET.as_bytes()).unwrap(),
    )
    .unwrap();
    format!("Bearer {token}")
}

/// The application's controller: `/trace` answers the current context as `traceparent` text,
/// or `none`, and `/incoming` echoes the `traceparent` header the handler received.
struct Trace;
impl Controller for Trace {
    fn routes(self: Arc<Self>) -> Vec<Route> {
        vec![
            Route::new(HttpMethod::Get, "/trace", |_| async {
                TraceContext::current().map_or_else(|| "none".to_owned(), |c| c.traceparent())
            }),
            Route::new(HttpMethod::Get, "/incoming", |req| async move {
                req.headers
                    .get("traceparent")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("absent")
                    .to_owned()
            }),
        ]
    }
}

fn trace_controller(b: oxbloom_di::ContainerBuilder) -> oxbloom_di::ContainerBuilder {
    b.instance(Trace)
        .provides(|c: Arc<Trace>| -> Arc<dyn Controller> { c })
}

/// The secured slice with the JWT section and `extra` configuration text.
fn secured(extra: &str) -> TestApp {
    TestApp::secured()
        .auto_configuration::<TracingAutoConfiguration>()
        .configure(trace_controller)
        .config_str(format!("{}{extra}", jwt_section()))
}

fn runner() -> ContextRunner {
    ContextRunner::new().auto_configuration::<TracingAutoConfiguration>()
}

#[tokio::test]
async fn filter_is_registered_by_default_and_the_context_reaches_a_handler_behind_the_security_chain()
 {
    runner()
        .run(|view| {
            assert!(view.contains::<TracingSettings>());
            assert!(view.contains::<TracingFilter>());
            assert!(view.contains::<dyn Filter>());
        })
        .await;

    let app = secured("").start().await;
    let res = app
        .client()
        .get("/trace")
        .header("authorization", bearer().as_str())
        .header("traceparent", PARENT)
        .send()
        .await;
    assert_eq!(res.status(), 200);
    let seen = TraceContext::parse_traceparent(&res.text()).unwrap();
    assert_eq!(seen.trace_id.to_string(), TRACE_ID);
    assert_ne!(seen.span_id.to_string(), "00f067aa0ba902b7");

    // Without a header the request starts a trace of its own.
    let res = app
        .client()
        .get("/trace")
        .header("authorization", bearer().as_str())
        .send()
        .await;
    let fresh = TraceContext::parse_traceparent(&res.text()).unwrap();
    assert_ne!(fresh.trace_id.to_string(), TRACE_ID);
    app.stop().await;
}

#[tokio::test]
async fn a_rejected_request_answers_no_trace_header_and_never_echoes_the_incoming_ones() {
    let app = secured("").start().await;
    // No `authorization`: the security chain answers 401 behind the tracing slot.
    let res = app
        .client()
        .get("/trace")
        .header("traceparent", PARENT)
        .header("tracestate", "congo=t61rcWkgMzE")
        .send()
        .await;
    assert_eq!(res.status(), 401);
    let body = res.text();
    let headers = res.into_inner().headers().clone();
    assert!(headers.get("traceparent").is_none(), "{headers:?}");
    assert!(headers.get("tracestate").is_none(), "{headers:?}");
    for forbidden in ["4bf92f35", "00f067aa", "congo"] {
        assert!(!body.contains(forbidden), "{body}");
    }
    app.stop().await;
}

#[tokio::test]
async fn disabled_registers_no_filter_and_leaves_the_request_unchanged() {
    runner()
        .config_str("[management.tracing]\nenabled = false\n")
        .run(|view| {
            assert!(!view.contains::<TracingSettings>());
            assert!(!view.contains::<TracingFilter>());
        })
        .await;

    let off = secured("[management.tracing]\nenabled = false\n")
        .start()
        .await;
    let (text, off_headers) = probe(&off, "/trace").await;
    assert_eq!(text, "none");
    // The handler sees the caller's header unchanged.
    assert_eq!(probe(&off, "/incoming").await.0, PARENT);
    off.stop().await;

    // The same request on an application without the group has the same response headers.
    let excluded = TestApp::secured()
        .configure(trace_controller)
        .config_str(jwt_section())
        .start()
        .await;
    let (text, headers) = probe(&excluded, "/trace").await;
    assert_eq!(text, "none");
    assert_eq!(headers, off_headers);
    excluded.stop().await;
}

/// The body and the sorted response header names of an authenticated request that carries a
/// `traceparent`.
async fn probe(app: &RunningApp, path: &str) -> (String, Vec<String>) {
    let res = app
        .client()
        .get(path)
        .header("authorization", bearer().as_str())
        .header("traceparent", PARENT)
        .send()
        .await;
    let text = res.text();
    let mut names: Vec<String> = res
        .into_inner()
        .headers()
        .keys()
        .map(|k| k.as_str().to_owned())
        .collect();
    names.sort();
    (text, names)
}

#[tokio::test]
async fn trust_incoming_false_from_the_key_starts_a_new_trace() {
    let app = secured("[management.tracing]\ntrust-incoming = false\n")
        .start()
        .await;
    let res = app
        .client()
        .get("/trace")
        .header("authorization", bearer().as_str())
        .header("traceparent", PARENT)
        .send()
        .await;
    let seen = TraceContext::parse_traceparent(&res.text()).unwrap();
    assert_ne!(seen.trace_id.to_string(), TRACE_ID);
    app.stop().await;
}

#[tokio::test]
async fn an_application_tracing_filter_is_used_instead() {
    // The application's own filter does not trust incoming headers; the default would.
    let app = secured("")
        .configure(|b| {
            b.instance(TracingFilter::with_trust_incoming(false))
                .provides(|f: Arc<TracingFilter>| -> Arc<dyn Filter> { f })
        })
        .start()
        .await;
    let res = app
        .client()
        .get("/trace")
        .header("authorization", bearer().as_str())
        .header("traceparent", PARENT)
        .send()
        .await;
    let seen = TraceContext::parse_traceparent(&res.text()).unwrap();
    assert_ne!(seen.trace_id.to_string(), TRACE_ID);
    app.stop().await;

    // The group's default filter stands down: its `on_missing_bean` record for `TracingFilter`
    // did not match, so only the application's filter is registered.
    runner()
        .configure(|b| b.instance(TracingFilter::new()))
        .run(|view| {
            let report = view.conditions().to_string();
            assert_eq!(default_filter_records(view, false).len(), 1, "{report}");
            assert!(default_filter_records(view, true).is_empty(), "{report}");
        })
        .await;
    // Without an application filter the same record matches: exactly one default filter.
    runner()
        .run(|view| {
            let report = view.conditions().to_string();
            assert_eq!(default_filter_records(view, true).len(), 1, "{report}");
            assert!(default_filter_records(view, false).is_empty(), "{report}");
        })
        .await;
}

/// The `on_missing_bean` records of the default `TracingFilter` bean (a closure in the boot
/// module) whose outcome is `matched`.
fn default_filter_records(view: &oxbloom_test::ContextView<'_>, matched: bool) -> Vec<String> {
    view.conditions()
        .records()
        .iter()
        .filter(|r| {
            r.condition() == "on_missing_bean"
                && r.registration().contains("autoconfigure/trace.rs")
        })
        .filter(|r| r.matched() == matched)
        .map(|r| r.registration().to_owned())
        .collect()
}

#[tokio::test]
async fn bad_key_and_bad_value_fail_the_build_with_the_config_error() {
    for (toml, key) in [
        ("[management.tracing]\nunknown = 1\n", "`unknown`"),
        (
            "[management.tracing]\ntrust-incoming = \"maybe\"\n",
            "management.tracing.trust-incoming",
        ),
    ] {
        let error = secured(toml).start_failing().await;
        assert_eq!(error.phase(), StartupPhase::Container, "{toml}");
        let text = error
            .find_cause::<ConfigError>()
            .expect("a ConfigError cause")
            .to_string();
        assert!(text.contains(key), "{key}: {text}");
        assert!(!text.contains("maybe"), "{text}");
    }
}

#[tokio::test]
async fn conditions_report_names_the_skip_reason() {
    runner()
        .config_str("[management.tracing]\nenabled = false\n")
        .run(|view| {
            let report = view.conditions().to_string();
            let record = view
                .conditions()
                .records()
                .iter()
                .find(|r| r.registration().contains("TracingAutoConfiguration") && !r.matched())
                .unwrap_or_else(|| panic!("no skip of the tracing group: {report}"));
            assert!(
                record.reason().contains("management.tracing.enabled"),
                "{}",
                record.reason()
            );
        })
        .await;
}

#[test]
fn property_metadata_lists_both_keys() {
    let metadata = TracingAutoConfiguration::properties();
    let keys: Vec<_> = metadata.iter().map(|p| p.key).take(2).collect();
    assert_eq!(
        keys,
        [
            "management.tracing.enabled",
            "management.tracing.trust-incoming"
        ]
    );
    // With the feature `otlp` the eight `management.tracing.otlp` keys follow
    // (`tests/otlp_autoconfig.rs`).
    let total = if cfg!(feature = "otlp") { 10 } else { 2 };
    assert_eq!(metadata.len(), total);
    for ((key, kind, default, description), p) in TracingSettings::PROPERTIES.iter().zip(metadata) {
        assert_eq!(p.key, *key);
        assert_eq!(p.type_name, *kind);
        assert_eq!(p.default, Some(*default));
        assert_eq!(p.description, *description);
    }
    let listed = oxbloom_boot::OxbloomApplication::builder()
        .auto_configuration::<TracingAutoConfiguration>()
        .property_metadata()
        .iter()
        .filter(|p| p.key.starts_with("management.tracing."))
        .count();
    assert_eq!(listed, total);
}

#[cfg(not(feature = "otlp"))]
#[tokio::test]
async fn otlp_section_without_the_feature_fails_naming_the_feature() {
    // Any `management.tracing.otlp` section, also one that turns the export off.
    for toml in [
        "[management.tracing.otlp]\nenabled = false\n",
        "[management.tracing.otlp]\nenabled = true\nendpoint = \"https://collector.test\"\n",
    ] {
        let error = secured(toml).start_failing().await;
        assert_eq!(error.phase(), StartupPhase::Container, "{toml}");
        let text = error
            .find_cause::<ConfigError>()
            .expect("a ConfigError cause")
            .to_string();
        assert!(text.contains("management.tracing.otlp"), "{text}");
        assert!(text.contains("`otlp`"), "{text}");
        assert!(!text.contains("collector.test"), "{text}");
    }
}

#[cfg(feature = "actuator")]
#[tokio::test]
async fn management_tracing_is_accepted_by_the_actuator_settings() {
    use oxbloom_boot::ActuatorAutoConfiguration;
    let app = TestApp::web()
        .auto_configuration::<TracingAutoConfiguration>()
        .auto_configuration::<ActuatorAutoConfiguration>()
        .configure(trace_controller)
        .config_str("[management.tracing]\ntrust-incoming = false\n")
        .start()
        .await;
    assert_eq!(
        app.client().get("/actuator/health").send().await.status(),
        200
    );
    app.stop().await;
}
