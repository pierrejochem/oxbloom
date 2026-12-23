//! Tests for `TracingSettings`.

use oxbloom_config::{Config, ConfigError};
use oxbloom_observability::TracingSettings;

fn read(toml: &str) -> Result<TracingSettings, ConfigError> {
    TracingSettings::from_config(&Config::from_str(toml).unwrap())
}

fn error_of(toml: &str) -> String {
    read(toml).expect_err(toml).to_string()
}

#[test]
fn defaults_are_enabled_and_trusting() {
    let expected = TracingSettings::default();
    assert_eq!(TracingSettings::default(), expected);
    assert_eq!(read("").unwrap(), expected);
    assert_eq!(read("[management.tracing]").unwrap(), expected);
}

#[test]
fn both_keys_are_read() {
    let settings = read("[management.tracing]\nenabled = false\ntrust-incoming = false").unwrap();
    let mut expected = TracingSettings::default();
    expected.enabled = false;
    expected.trust_incoming = false;
    assert_eq!(settings, expected);
    let settings = read("[management.tracing]\ntrust-incoming = false").unwrap();
    assert!(settings.enabled && !settings.trust_incoming);
}

#[test]
fn unknown_key_under_management_tracing_names_the_key() {
    let text = error_of("[management.tracing]\ntrust-incomming = false");
    assert!(text.contains("management.tracing"), "{text}");
    assert!(text.contains("trust-incomming"), "{text}");
    assert!(text.contains("expected"), "{text} lists no valid keys");
    let text = error_of("[management.tracing.sampler]\nratio = 1");
    assert!(text.contains("management.tracing"), "{text}");
}

#[test]
fn a_wrong_type_is_an_error_without_the_value() {
    for toml in [
        "[management.tracing]\nenabled = \"secret-value-42\"",
        "[management.tracing]\ntrust-incoming = \"secret-value-42\"",
        "[management.tracing]\ntrust-incoming = 42424242",
        "[management]\ntracing = \"secret-value-42\"",
    ] {
        let text = error_of(toml);
        assert!(text.contains("management.tracing"), "{toml}: {text}");
        assert!(!text.contains("secret-value-42"), "{toml}: {text}");
        assert!(!text.contains("42424242"), "{toml}: {text}");
    }
}

#[test]
fn other_management_keys_are_ignored() {
    let settings = read(
        "[management.metrics]\nenabled = false\n[management.endpoints]\nbase-path = \"/ops\"\n\
         [management.tracer]\nanything = 1",
    )
    .unwrap();
    assert_eq!(settings, TracingSettings::default());
}

#[test]
fn properties_list_both_keys_with_a_default_and_a_description() {
    let keys: Vec<(&str, &str, &str)> = TracingSettings::PROPERTIES
        .iter()
        .map(|p| (p.0, p.1, p.2))
        .collect();
    assert_eq!(
        keys,
        [
            ("management.tracing.enabled", "boolean", "true"),
            ("management.tracing.trust-incoming", "boolean", "true"),
        ]
    );
    for (_, _, _, description) in TracingSettings::PROPERTIES {
        assert!(description.ends_with('.'), "{description}");
    }
}

#[cfg(not(feature = "otlp"))]
#[test]
fn otlp_section_without_the_feature_names_the_feature() {
    let text = error_of("[management.tracing.otlp]\nenabled = false");
    assert!(text.contains("management.tracing.otlp"), "{text}");
    assert!(
        text.contains("needs the cargo feature `otlp` of oxbloom-observability"),
        "{text}"
    );
}
