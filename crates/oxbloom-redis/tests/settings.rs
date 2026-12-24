//! The `redis.*` keys: defaults, refusals and secret hygiene.

use std::time::Duration;

use oxbloom_config::Config;
use oxbloom_redis::{PROPERTIES, RedisSettings};

fn read(toml: &str) -> Result<RedisSettings, oxbloom_config::ConfigError> {
    RedisSettings::from_config(&Config::from_str(toml).unwrap())
}

fn error(toml: &str) -> String {
    read(toml).unwrap_err().to_string()
}

#[test]
fn defaults() {
    let settings = read("[redis]\nurl = \"redis://localhost\"").unwrap();
    assert_eq!(settings.url.expose(), "redis://localhost");
    assert_eq!(settings.ssl_bundle, None);
    assert_eq!(settings.connect_timeout, Duration::from_secs(5));
    assert_eq!(settings.command_timeout, Duration::from_secs(2));
    assert!(settings.connect_on_startup);
    assert_eq!(settings.session_key_prefix, "oxbloom:session:");
}

#[test]
fn every_key_is_read() {
    let settings = read(
        "[redis]\nurl = \"rediss://localhost\"\nssl-bundle = \"cache\"\n\
         connect-timeout = \"1s\"\ncommand-timeout = \"300ms\"\nconnect-on-startup = false\n\
         [redis.session]\nkey-prefix = \"app:\"",
    )
    .unwrap();
    assert_eq!(settings.ssl_bundle.as_deref(), Some("cache"));
    assert_eq!(settings.connect_timeout, Duration::from_secs(1));
    assert_eq!(settings.command_timeout, Duration::from_millis(300));
    assert!(!settings.connect_on_startup);
    assert_eq!(settings.session_key_prefix, "app:");
}

#[test]
fn missing_url_names_redis_url() {
    assert!(error("").contains("redis.url"));
    assert!(error("[redis]\nconnect-on-startup = false").contains("redis.url"));
}

#[test]
fn unknown_key_fails() {
    let url = "[redis]\nurl = \"redis://localhost\"\n";
    let err = error(&format!("{url}pool-size = 3"));
    assert!(err.contains("redis") && err.contains("pool"), "{err}");
    let err = error(&format!("{url}[redis.session]\nttl = \"1s\""));
    assert!(err.contains("redis") && err.contains("ttl"), "{err}");
}

#[test]
fn zero_timeout_fails() {
    for key in ["connect-timeout", "command-timeout"] {
        let err = error(&format!(
            "[redis]\nurl = \"redis://localhost\"\n{key} = \"0s\""
        ));
        assert!(err.contains(&format!("redis.{key}")), "{err}");
    }
}

#[test]
fn empty_ssl_bundle_fails() {
    let err = error("[redis]\nurl = \"rediss://localhost\"\nssl-bundle = \"\"");
    assert!(err.contains("redis.ssl-bundle"), "{err}");
}

#[test]
fn errors_and_debug_hide_the_url() {
    let url = "url = \"redis://user:hunter2@secret-host\"";
    let settings = read(&format!("[redis]\n{url}")).unwrap();
    let debug = format!("{settings:?}");
    for extra in [
        "nope = 1",
        "command-timeout = \"0s\"",
        "connect-timeout = \"soon\"",
    ] {
        let err = read(&format!("[redis]\n{url}\n{extra}")).unwrap_err();
        for text in [err.to_string(), format!("{err:?}")] {
            assert!(!text.contains("hunter2"), "{text}");
            assert!(!text.contains("secret-host"), "{text}");
        }
    }
    assert!(!debug.contains("hunter2") && !debug.contains("secret-host"));
}

#[test]
fn every_key_has_a_property() {
    let keys: Vec<_> = PROPERTIES.iter().map(|p| p.0).collect();
    assert_eq!(
        keys,
        [
            "redis.url",
            "redis.ssl-bundle",
            "redis.connect-timeout",
            "redis.command-timeout",
            "redis.connect-on-startup",
            "redis.session.key-prefix",
        ]
    );
}
