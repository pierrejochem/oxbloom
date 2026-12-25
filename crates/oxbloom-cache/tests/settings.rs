//! The `cache.*` keys.

use std::time::Duration;

use oxbloom_cache::{CacheSettings, CacheType, PROPERTIES};
use oxbloom_config::{Config, ConfigError};

fn settings(toml: &str) -> Result<CacheSettings, ConfigError> {
    CacheSettings::from_config(&Config::from_str(toml).unwrap())
}

fn invalid_key(toml: &str) -> String {
    match settings(toml).unwrap_err() {
        ConfigError::Invalid { key, .. } => key,
        other => panic!("{other}"),
    }
}

#[test]
fn defaults() {
    for toml in ["", "[cache]"] {
        let s = settings(toml).unwrap();
        assert_eq!(s.kind, CacheType::Memory);
        assert_eq!(s.ttl, Duration::from_secs(600));
        assert_eq!(s.max_entries, 10_000);
        assert!(s.caches.is_empty());
        assert_eq!(s.redis_key_prefix, "oxbloom:cache:");
    }
    assert_eq!(settings("").unwrap(), CacheSettings::default());
}

#[test]
fn every_key_is_read() {
    let s = settings(
        "[cache]\ntype = \"redis\"\nttl = \"1ms\"\nmax-entries = 5\n[cache.redis]\nkey-prefix = \"app:\"",
    )
    .unwrap();
    assert_eq!(s.kind, CacheType::Redis);
    assert_eq!(s.ttl, Duration::from_millis(1));
    assert_eq!(s.max_entries, 5);
    assert_eq!(s.redis_key_prefix, "app:");
    assert_eq!(
        settings("[cache]\ntype = \"none\"").unwrap().kind,
        CacheType::None
    );
    assert_eq!(
        settings("[cache]\ntype = \"memory\"").unwrap().kind,
        CacheType::Memory
    );
}

#[test]
fn per_cache_overrides() {
    let s =
        settings("[cache.caches.users]\nttl = \"1s\"\n[cache.caches.Orders_v2]\nmax-entries = 7")
            .unwrap();
    assert_eq!(s.caches["users"].ttl, Some(Duration::from_secs(1)));
    assert_eq!(s.caches["users"].max_entries, None);
    assert_eq!(s.caches["Orders_v2"].ttl, None);
    assert_eq!(s.caches["Orders_v2"].max_entries, Some(7));
}

#[test]
fn unknown_key_fails() {
    for (toml, table, field) in [
        ("[cache]\ntll = \"1s\"", "cache", "tll"),
        ("[cache.redis]\nprefix = \"a\"", "cache.redis", "prefix"),
        (
            "[cache.caches.users]\ntype = \"none\"",
            "cache.caches.users",
            "type",
        ),
    ] {
        let err = settings(toml).unwrap_err().to_string();
        assert!(err.contains(&format!("`{table}`")), "{err}");
        assert!(err.contains(&format!("`{field}`")), "{err}");
    }
}

#[test]
fn zero_ttl_fails() {
    assert_eq!(invalid_key("[cache]\nttl = \"0s\""), "cache.ttl");
    assert_eq!(invalid_key("[cache]\nttl = \"999us\""), "cache.ttl");
    assert_eq!(
        invalid_key("[cache.caches.users]\nttl = \"0s\""),
        "cache.caches.users.ttl"
    );
    assert_eq!(invalid_key("[cache]\nmax-entries = 0"), "cache.max-entries");
    assert_eq!(
        invalid_key("[cache.caches.users]\nmax-entries = 0"),
        "cache.caches.users.max-entries"
    );
}

#[test]
fn bad_type_fails() {
    let err = settings("[cache]\ntype = \"hunter2\"")
        .unwrap_err()
        .to_string();
    assert!(err.contains("cache.type"), "{err}");
    assert!(!err.contains("hunter2"), "{err}");
    assert_eq!(invalid_key("[cache]\nttl = \"soon\""), "cache.ttl");
    assert_eq!(
        invalid_key("[cache]\nmax-entries = \"many\""),
        "cache.max-entries"
    );
}

#[test]
fn bad_cache_name_fails() {
    assert_eq!(
        invalid_key("[cache.caches.\"a:b\"]\nttl = \"1s\""),
        "cache.caches.a:b"
    );
}

#[test]
fn the_property_metadata_lists_every_key() {
    let keys: Vec<&str> = PROPERTIES.iter().map(|p| p.0).collect();
    assert_eq!(
        keys,
        [
            "cache.type",
            "cache.ttl",
            "cache.max-entries",
            "cache.caches.<name>.ttl",
            "cache.caches.<name>.max-entries",
            "cache.redis.key-prefix",
        ]
    );
}
