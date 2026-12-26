//! The `amqp.*` keys.
#![cfg(feature = "amqp")]

use std::time::Duration;

use oxbloom_config::{Config, ConfigError};
use oxbloom_messaging::amqp::{AmqpSettings, PROPERTIES};

fn settings(toml: &str) -> Result<AmqpSettings, ConfigError> {
    AmqpSettings::from_config(&Config::from_str(toml).unwrap())
}

fn refused(line: &str, key: &str) {
    let error = settings(&format!("[amqp]\nurl = \"amqp://u:s3cret@broker\"\n{line}"))
        .expect_err(line)
        .to_string();
    assert!(error.contains(key), "{line}: {error}");
    assert!(!error.contains("s3cret"), "{error}");
}

#[test]
fn defaults() {
    let settings = settings("[amqp]\nurl = \"amqp://broker\"").unwrap();
    assert_eq!(settings.url.expose(), "amqp://broker");
    assert_eq!(settings.ssl_bundle, None);
    assert_eq!(settings.connect_timeout, Duration::from_secs(5));
    assert_eq!(settings.publish_timeout, Duration::from_secs(5));
    assert_eq!(settings.heartbeat, Duration::from_secs(30));
    assert!(settings.connect_on_startup);
    assert_eq!(settings.prefetch, 10);
    assert_eq!(settings.shutdown_timeout, Duration::from_secs(20));
    assert!(settings.declare);
}

#[test]
fn retry_delays_default() {
    let settings = settings("[amqp]\nurl = \"amqp://broker\"").unwrap();
    assert_eq!(
        settings.retry_delays,
        [10, 60, 600, 3600].map(Duration::from_secs)
    );
}

#[test]
fn retry_delays_are_read() {
    let settings = settings(
        "[amqp]\nurl = \"amqp://broker\"\n[amqp.jobs]\n\
         retry-delays = [\"1ms\", \"2s\", \"4294967295ms\"]",
    )
    .unwrap();
    assert_eq!(
        settings.retry_delays,
        [1, 2000, 4_294_967_295].map(Duration::from_millis)
    );
}

#[test]
fn retry_delays_are_checked() {
    for delays in [
        "[]",
        "[\"0s\"]",
        "[\"999us\"]",
        "[\"1s\", \"0s\"]",
        "[\"4294967296ms\"]",
    ] {
        refused(
            &format!("jobs.retry-delays = {delays}"),
            "amqp.jobs.retry-delays",
        );
    }
    refused("jobs.retry-delay = [\"1s\"]", "amqp.jobs");
    refused("jobs.retry-delay = [\"1s\"]", "retry");
}

#[test]
fn every_key_is_read() {
    let settings = settings(
        "[amqp]\nurl = \"amqps://broker\"\nssl-bundle = \"mq\"\nconnect-timeout = \"1s\"\n\
         publish-timeout = \"2s\"\nheartbeat = \"3s\"\nconnect-on-startup = false\n\
         prefetch = 4\nshutdown-timeout = \"6s\"\ndeclare = false",
    )
    .unwrap();
    assert_eq!(settings.ssl_bundle.as_deref(), Some("mq"));
    assert_eq!(settings.connect_timeout, Duration::from_secs(1));
    assert_eq!(settings.publish_timeout, Duration::from_secs(2));
    assert_eq!(settings.heartbeat, Duration::from_secs(3));
    assert!(!settings.connect_on_startup);
    assert_eq!(settings.prefetch, 4);
    assert_eq!(settings.shutdown_timeout, Duration::from_secs(6));
    assert!(!settings.declare);
}

#[test]
fn missing_url_names_key() {
    for toml in ["", "[amqp]\nprefetch = 1"] {
        let error = settings(toml).unwrap_err().to_string();
        assert!(error.contains("amqp.url"), "{error}");
    }
}

#[test]
fn unknown_key_is_refused() {
    refused("prefech = 1", "prefech");
    refused("prefech = 1", "amqp");
}

#[test]
fn zero_timeouts_and_zero_prefetch_are_refused() {
    for key in [
        "connect-timeout",
        "publish-timeout",
        "heartbeat",
        "shutdown-timeout",
    ] {
        refused(&format!("{key} = \"0s\""), &format!("amqp.{key}"));
    }
    refused("prefetch = 0", "amqp.prefetch");
    refused("prefetch = 70000", "amqp.prefetch");
    refused("ssl-bundle = \"\"", "amqp.ssl-bundle");
}

#[test]
fn a_heartbeat_outside_the_protocol_range_is_refused() {
    // AMQP counts whole seconds in 16 bits; 0 would switch the heartbeat off.
    refused("heartbeat = \"500ms\"", "amqp.heartbeat");
    refused("heartbeat = \"65536s\"", "amqp.heartbeat");
}

#[test]
fn debug_hides_url() {
    let settings = settings("[amqp]\nurl = \"amqp://u:s3cret@broker\"").unwrap();
    let debug = format!("{settings:?}");
    assert!(
        !debug.contains("s3cret") && !debug.contains("broker"),
        "{debug}"
    );
}

#[test]
fn properties_list_every_key() {
    let keys: Vec<&str> = PROPERTIES.iter().map(|property| property.0).collect();
    assert_eq!(
        keys,
        [
            "amqp.url",
            "amqp.ssl-bundle",
            "amqp.connect-timeout",
            "amqp.publish-timeout",
            "amqp.heartbeat",
            "amqp.connect-on-startup",
            "amqp.prefetch",
            "amqp.shutdown-timeout",
            "amqp.declare",
            "amqp.jobs.retry-delays",
        ]
    );
}
