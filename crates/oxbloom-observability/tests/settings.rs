//! Tests for `MetricsSettings`.

use oxbloom_config::{Config, ConfigError};
use oxbloom_observability::{Limits, MeterRegistry, MetricsSettings};

fn read(toml: &str) -> Result<MetricsSettings, ConfigError> {
    MetricsSettings::from_config(&Config::from_str(toml).unwrap())
}

fn error_of(toml: &str) -> String {
    read(toml).expect_err(toml).to_string()
}

#[test]
fn defaults_match_the_spec() {
    let expected = MetricsSettings {
        enabled: true,
        max_meters: 10000,
        max_series: 1000,
        buckets: vec![
            0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
        ],
        http_server_enabled: true,
    };
    assert_eq!(MetricsSettings::default(), expected);
    assert_eq!(read("").unwrap(), expected);
    assert_eq!(MetricsSettings::default().limits(), Limits::default());
    let registry = MeterRegistry::new(MetricsSettings::default());
    assert_eq!(registry.dropped(), 0);
}

#[test]
fn reads_every_key() {
    let settings = read(
        "[management.metrics]\nenabled = false\nmax-meters = 5\nmax-series = 7\n\
         [management.metrics.timer]\nbuckets = [0.5, 1, 3600]\n\
         [management.metrics.http-server]\nenabled = false",
    )
    .unwrap();
    assert!(!settings.enabled && !settings.http_server_enabled);
    assert_eq!((settings.max_meters, settings.max_series), (5, 7));
    assert_eq!(settings.buckets, vec![0.5, 1.0, 3600.0]);
    let limits = settings.limits();
    assert_eq!((limits.max_meters, limits.max_series), (5, 7));
    assert_eq!(limits.buckets, vec![0.5, 1.0, 3600.0]);
}

#[test]
fn other_management_keys_are_left_alone() {
    let settings = read(
        "[management.endpoints]\nbase-path = \"/ops\"\n[management.health]\ntimeout = \"2s\"\n\
         [management.endpoint.metrics]\nenabled = false",
    )
    .unwrap();
    assert_eq!(settings, MetricsSettings::default());
}

#[test]
fn unknown_key_under_management_metrics_names_the_key() {
    for (toml, key) in [
        ("[management.metrics]\nmax-metres = 1", "management.metrics"),
        (
            "[management.metrics.timer]\nbucket = [1]",
            "management.metrics.timer",
        ),
        (
            "[management.metrics.http-server]\nenable = true",
            "management.metrics.http-server",
        ),
    ] {
        let text = error_of(toml);
        assert!(text.contains(key), "{text}");
        assert!(text.contains("expected"), "{text} lists no valid keys");
    }
    let text = error_of("[management.metrics]\nmax-metres = 1");
    assert!(text.contains("max-metres"), "{text}");
    assert!(text.contains("max_meters"), "{text}");
}

#[test]
fn buckets_must_be_ascending_positive_at_most_3600_and_1_to_30() {
    let key = "management.metrics.timer.buckets";
    let thirty: Vec<String> = (1..=30).map(|n| n.to_string()).collect();
    let thirty_one: Vec<String> = (1..=31).map(|n| n.to_string()).collect();
    assert_eq!(
        read(&format!(
            "[management.metrics.timer]\nbuckets = [{}]",
            thirty.join(",")
        ))
        .unwrap()
        .buckets
        .len(),
        30
    );
    for buckets in [
        "[]".to_string(),
        format!("[{}]", thirty_one.join(",")),
        "[0]".to_string(),
        "[-1]".to_string(),
        "[3600.5]".to_string(),
        "[1, 1]".to_string(),
        "[2, 1]".to_string(),
        "[nan]".to_string(),
        "[inf]".to_string(),
        "[\"a\"]".to_string(),
        "\"secret\"".to_string(),
    ] {
        let text = error_of(&format!("[management.metrics.timer]\nbuckets = {buckets}"));
        assert!(text.contains(key), "{buckets}: {text}");
    }
}

#[test]
fn zero_limits_are_rejected() {
    for key in ["max-meters", "max-series"] {
        let text = error_of(&format!("[management.metrics]\n{key} = 0"));
        assert!(
            text.contains(&format!("management.metrics.{key}")),
            "{text}"
        );
        assert!(read(&format!("[management.metrics]\n{key} = 1")).is_ok());
    }
    assert!(read("[management.metrics]\nmax-meters = -1").is_err());
    assert!(read("[management.metrics]\nmax-series = \"many\"").is_err());
    assert!(read("[management.metrics]\nenabled = \"yes\"").is_err());
}

#[test]
fn error_messages_do_not_repeat_the_value() {
    for toml in [
        "[management.metrics]\nmax-meters = 0",
        "[management.metrics]\nmax-series = 0",
        "[management.metrics]\nmax-meters = \"secret-value-42\"",
        "[management.metrics]\nenabled = \"secret-value-42\"",
        "[management.metrics.timer]\nbuckets = [1, 7777.5]",
        "[management.metrics.timer]\nbuckets = [9876.5]",
        "[management.metrics.timer]\nbuckets = [5, 3, 2468.5]",
        "[management.metrics.timer]\nbuckets = [-1357.5]",
        "[management.metrics.timer]\nbuckets = [\"secret-value-42\"]",
        "[management.metrics.timer]\nbuckets = \"secret-value-42\"",
    ] {
        let text = error_of(toml);
        for value in ["secret-value-42", "7777.5", "9876.5", "2468.5", "1357.5"] {
            assert!(!text.contains(value), "{toml}: {text}");
        }
    }
}

#[test]
fn properties_list_every_key_with_a_default_and_a_description() {
    let keys: Vec<&str> = MetricsSettings::PROPERTIES.iter().map(|p| p.0).collect();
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
    for (_, kind, default, description) in MetricsSettings::PROPERTIES {
        assert!(!kind.is_empty() && !default.is_empty());
        assert!(description.ends_with('.'), "{description}");
    }
}
