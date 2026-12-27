//! The `kafka.*` settings, their errors, and the connection check without a broker.
#![cfg(feature = "kafka")]

use std::time::{Duration, Instant};

use oxbloom_config::{Config, ConfigError};
use oxbloom_messaging::kafka::{
    KafkaError, KafkaSettings, PROPERTIES, SaslMechanism, TlsMaterial, check_connection,
    check_settings,
};

const SERVERS: &str = "[kafka]\nbootstrap-servers = \"localhost:9092\"\n";

fn settings(toml: &str) -> Result<KafkaSettings, ConfigError> {
    KafkaSettings::from_config(&Config::from_str(toml).unwrap())
}

fn with(lines: &str) -> Result<KafkaSettings, ConfigError> {
    settings(&format!("{SERVERS}{lines}"))
}

/// The message of the error of `lines`, which must name `key`.
fn refused(lines: &str, key: &str) -> String {
    let message = with(lines).unwrap_err().to_string();
    assert!(message.contains(key), "{key} is not in: {message}");
    message
}

#[test]
fn defaults_are_the_spec_values() {
    let settings = with("").unwrap();
    assert_eq!(settings.bootstrap_servers, "localhost:9092");
    assert_eq!(settings.group_id, None);
    assert!(!settings.tls);
    assert_eq!(settings.ssl_bundle, None);
    assert!(settings.sasl.is_none());
    assert_eq!(settings.connect_timeout, Duration::from_secs(5));
    assert_eq!(settings.publish_timeout, Duration::from_secs(5));
    assert!(settings.connect_on_startup);
    assert_eq!(settings.shutdown_timeout, Duration::from_secs(20));
    assert!(settings.declare);
    assert_eq!(settings.retry_attempts, 3);
    assert_eq!(settings.retry_delay, Duration::from_secs(1));
}

#[test]
fn every_key_is_read() {
    let settings = with(
        "group-id = \"shop\"\ntls = true\nssl-bundle = \"mq\"\n\
         connect-timeout = \"1s\"\npublish-timeout = \"2s\"\nconnect-on-startup = false\n\
         shutdown-timeout = \"3s\"\ndeclare = false\n\
         [kafka.sasl]\nmechanism = \"scram-sha-512\"\nusername = \"app\"\npassword = \"pw\"\n\
         [kafka.retry]\nattempts = 7\ndelay = \"4s\"",
    )
    .unwrap();
    assert_eq!(settings.group_id.as_deref(), Some("shop"));
    assert!(settings.tls && !settings.connect_on_startup && !settings.declare);
    assert_eq!(settings.ssl_bundle.as_deref(), Some("mq"));
    assert_eq!(settings.connect_timeout, Duration::from_secs(1));
    assert_eq!(settings.publish_timeout, Duration::from_secs(2));
    assert_eq!(settings.shutdown_timeout, Duration::from_secs(3));
    assert_eq!(settings.retry_attempts, 7);
    assert_eq!(settings.retry_delay, Duration::from_secs(4));
    let sasl = settings.sasl.unwrap();
    assert_eq!(sasl.mechanism, SaslMechanism::ScramSha512);
    assert_eq!(sasl.username, "app");
    assert_eq!(sasl.password.expose(), "pw");
}

#[test]
fn unknown_key_names_the_full_key() {
    refused("[kafka.sasl]\nuserame = \"app\"", "kafka.sasl.userame");
    refused("[kafka.retry]\nattempt = 1", "kafka.retry.attempt");
    refused("acks = 1", "kafka.acks");
}

#[test]
fn sasl_mechanism_needs_username_and_password() {
    let table = "[kafka.sasl]\nmechanism = \"plain\"\n";
    refused(&format!("{table}password = \"pw\""), "kafka.sasl.username");
    refused(&format!("{table}username = \"app\""), "kafka.sasl.password");
    refused(
        &format!("{table}username = \"\"\npassword = \"pw\""),
        "kafka.sasl.username",
    );
    refused(
        &format!("{table}username = \"app\"\npassword = \"\""),
        "kafka.sasl.password",
    );
    refused(
        "[kafka.sasl]\nusername = \"app\"\npassword = \"pw\"",
        "kafka.sasl.mechanism",
    );
}

#[test]
fn unknown_mechanism_is_refused() {
    let message = refused(
        "[kafka.sasl]\nmechanism = \"gssapi\"\nusername = \"app\"\npassword = \"pw\"",
        "kafka.sasl.mechanism",
    );
    assert!(!message.contains("gssapi"), "{message}");
}

#[test]
fn ssl_bundle_without_tls_is_refused() {
    refused("ssl-bundle = \"mq\"", "kafka.ssl-bundle");
    refused("tls = true\nssl-bundle = \"\"", "kafka.ssl-bundle");

    let mut settings = with("tls = true\nssl-bundle = \"mq\"").unwrap();
    let material = TlsMaterial::default();
    // A configured bundle never falls back to the system roots.
    assert_eq!(check_settings(&settings, &material), Err(KafkaError::Tls));
    settings.tls = false;
    assert_eq!(
        check_settings(&settings, &material),
        Err(KafkaError::BundleWithoutTls)
    );
}

#[test]
fn retry_attempts_zero_is_refused() {
    refused("[kafka.retry]\nattempts = 0", "kafka.retry.attempts");
}

#[test]
fn empty_bootstrap_servers_is_refused() {
    for toml in [
        "",
        "[kafka]\ngroup-id = \"shop\"",
        "[kafka]\nbootstrap-servers = \" \"",
    ] {
        let message = settings(toml).unwrap_err().to_string();
        assert!(message.contains("kafka.bootstrap-servers"), "{message}");
    }
}

#[test]
fn empty_group_id_and_zero_timeouts_are_refused() {
    refused("group-id = \"\"", "kafka.group-id");
    for key in ["connect-timeout", "publish-timeout", "shutdown-timeout"] {
        refused(&format!("{key} = \"0s\""), &format!("kafka.{key}"));
    }
}

#[test]
fn every_property_is_a_key_the_settings_read() {
    for (key, ..) in PROPERTIES {
        let key = key.strip_prefix("kafka.").unwrap();
        // A list of words is never a valid value, so a known key fails for its type.
        let servers = if key == "bootstrap-servers" {
            "[kafka]\n"
        } else {
            SERVERS
        };
        let message = match settings(&format!("{servers}{key} = [\"x\", \"y\", \"z\"]")) {
            Err(error) => error.to_string(),
            Ok(_) => panic!("{key} takes a list"),
        };
        assert!(!message.contains("unknown key"), "{key}: {message}");
    }
    assert_eq!(PROPERTIES.len(), 14);
}

#[tokio::test]
async fn no_error_or_debug_output_holds_the_password() {
    let sasl = "connect-timeout = \"200ms\"\n[kafka.sasl]\nmechanism = \"scram-sha-256\"\n\
         username = \"app\"\npassword = \"hunter2\"";
    let settings = settings(&format!(
        "[kafka]\nbootstrap-servers = \"127.0.0.1:1\"\n{sasl}"
    ))
    .unwrap();
    assert!(!format!("{settings:?}").contains("hunter2"));

    let error = check_connection(&settings, &TlsMaterial::default())
        .await
        .unwrap_err();
    assert!(!format!("{error} {error:?}").contains("hunter2"));

    // A wrong type of the password, and an error next to it.
    for lines in [
        "[kafka.sasl]\nmechanism = \"plain\"\nusername = \"app\"\npassword = [\"hunter2\"]",
        "[kafka.sasl]\nmechanism = \"nope\"\nusername = \"app\"\npassword = \"hunter2\"",
    ] {
        let error = with(lines).unwrap_err();
        assert!(!format!("{error} {error:?}").contains("hunter2"), "{error}");
    }
}

#[tokio::test]
async fn a_closed_port_fails_the_check_within_connect_timeout() {
    // Bound and dropped: nothing listens on the port.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let settings = settings(&format!(
        "[kafka]\nbootstrap-servers = \"127.0.0.1:{port}\"\nconnect-timeout = \"1s\""
    ))
    .unwrap();
    let started = Instant::now();
    let result = check_connection(&settings, &TlsMaterial::default()).await;
    assert_eq!(result, Err(KafkaError::Connect));
    let taken = started.elapsed();
    assert!(taken < Duration::from_secs(2), "{taken:?}");
}

#[test]
fn a_password_that_is_no_string_is_not_in_the_error() {
    for value in [
        "987654321",
        "-987654321",
        "98765.4321",
        "true",
        "[987654321]",
    ] {
        let table = "[kafka.sasl]\nmechanism = \"plain\"\nusername = \"app\"\n";
        let error = with(&format!("{table}password = {value}")).unwrap_err();
        let shown = format!("{error} {error:?}");
        assert!(shown.contains("kafka.sasl.password"), "{shown}");
        assert!(!shown.contains(value.trim_matches(['[', ']'])), "{shown}");
    }
}
