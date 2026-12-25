//! `CacheAutoConfiguration`: the `CacheManager` and the store of the `cache.*` keys, run in
//! process. No test needs a Redis server.

#![cfg(feature = "cache")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use oxbloom_boot::{AutoConfiguration, CacheAutoConfiguration};
use oxbloom_cache::{CacheError, CacheManager, CacheSettings, CacheStore};
use oxbloom_config::ConfigError;
use oxbloom_test::ContextRunner;

fn runner(config: &str) -> ContextRunner {
    ContextRunner::new()
        .config_str(config)
        .auto_configuration::<CacheAutoConfiguration>()
}

/// The manager of a run that succeeds.
async fn manager(runner: ContextRunner) -> CacheManager {
    let found = Arc::new(Mutex::new(None));
    let slot = found.clone();
    runner
        .run(move |view| {
            *slot.lock().unwrap() = Some((*view.get::<CacheManager>().unwrap()).clone());
        })
        .await;
    let manager = found.lock().unwrap().take();
    manager.expect("a manager")
}

#[tokio::test]
async fn memory_manager_from_config() {
    let manager = manager(runner(
        "[cache]\nttl = \"1m\"\n[cache.caches.short]\nttl = \"2s\"",
    ))
    .await;
    let debug = format!("{manager:?}");
    assert!(debug.contains("60s") && debug.contains("2s"), "{debug}");
    let users = manager.cache("users").unwrap();
    users.put(&1, "ann").await.unwrap();
    assert_eq!(
        users.get::<String>(&1).await.unwrap().as_deref(),
        Some("ann")
    );
}

/// How many of the keys `0..100` the cache holds.
async fn held(manager: &CacheManager, name: &str) -> usize {
    let cache = manager.cache(name).unwrap();
    let mut held = 0;
    for key in 0..100 {
        held += usize::from(cache.get::<u32>(&key).await.unwrap().is_some());
    }
    held
}

#[tokio::test]
async fn max_entries_of_one_cache_bounds_that_cache() {
    let manager = manager(runner("[cache.caches.small]\nmax-entries = 1")).await;
    for name in ["small", "other"] {
        let cache = manager.cache(name).unwrap();
        for key in 0..100_u32 {
            cache.put(&key, &key).await.unwrap();
        }
    }
    // The memory store evicts in the background.
    tokio::time::timeout(Duration::from_secs(10), async {
        while held(&manager, "small").await > 1 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("`small` holds more than one entry");
    assert_eq!(held(&manager, "other").await, 100);
}

#[tokio::test]
async fn max_entries_bounds_every_cache() {
    let manager = manager(runner("[cache]\nmax-entries = 1")).await;
    let cache = manager.cache("users").unwrap();
    for key in 0..100_u32 {
        cache.put(&key, &key).await.unwrap();
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        while held(&manager, "users").await > 1 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("more than one entry");
}

#[tokio::test]
async fn no_cache_table_no_manager() {
    runner("")
        .run(|view| {
            assert!(!view.contains::<CacheSettings>());
            assert!(!view.contains::<dyn CacheStore>());
            assert!(!view.contains::<CacheManager>());
        })
        .await;
}

#[tokio::test]
async fn type_none_never_stores() {
    let users = manager(runner("[cache]\ntype = \"none\""))
        .await
        .cache("users")
        .unwrap();
    users.put(&1, "ann").await.unwrap();
    assert_eq!(users.get::<String>(&1).await.unwrap(), None);
}

/// A store that refuses every operation, so a test sees that it is the one in use.
struct Refusing;

#[async_trait]
impl CacheStore for Refusing {
    async fn get(&self, _: &str, _: &str) -> Result<Option<Vec<u8>>, CacheError> {
        Err(CacheError::Store)
    }

    async fn put(&self, _: &str, _: &str, _: Vec<u8>, _: Duration) -> Result<(), CacheError> {
        Err(CacheError::Store)
    }

    async fn remove(&self, _: &str, _: &str) -> Result<(), CacheError> {
        Err(CacheError::Store)
    }

    async fn clear(&self, _: &str) -> Result<(), CacheError> {
        Err(CacheError::Store)
    }
}

/// `type = "redis"` would fail here, with or without the feature, if boot built its own store.
#[tokio::test]
async fn application_store_wins() {
    let manager = manager(runner("[cache]\ntype = \"redis\"").configure(|b| {
        b.bean(|| Refusing)
            .provides(|s: Arc<Refusing>| -> Arc<dyn CacheStore> { s })
    }))
    .await;
    let users = manager.cache("users").unwrap();
    assert_eq!(users.get::<String>(&1).await, Err(CacheError::Store));
}

#[tokio::test]
async fn application_manager_wins() {
    let manager = manager(runner("[cache]").configure(|b| {
        b.bean(|| {
            let settings = CacheSettings {
                ttl: Duration::from_secs(7),
                ..CacheSettings::default()
            };
            CacheManager::new(Arc::new(Refusing), &settings)
        })
    }))
    .await;
    assert!(format!("{manager:?}").contains("7s"));
}

/// The report of a run that fails on `key`.
async fn fails_on(config: &str, key: &'static str) {
    runner(config)
        .run_failing(move |view| {
            let error = view
                .error()
                .find_cause::<ConfigError>()
                .expect("a config error");
            assert!(
                matches!(error, ConfigError::Invalid { key: k, .. } if k == key),
                "{error:?}"
            );
            let report = view.error().analysis().expect("a report").to_string();
            assert!(report.contains(&format!("`{key}`")), "{report}");
            assert!(!report.contains("secret-value"), "{report}");
        })
        .await;
}

#[tokio::test]
async fn a_bad_value_names_its_key() {
    fails_on("[cache]\ntype = \"secret-value\"", "cache.type").await;
}

#[tokio::test]
async fn an_unknown_key_and_a_bad_bound_are_named() {
    runner("[cache]\nsize = 3")
        .run_failing(|view| {
            let report = view.error().analysis().expect("a report").to_string();
            assert!(report.contains("`cache.size`"), "{report}");
        })
        .await;
    fails_on(
        "[cache.caches.users]\nmax-entries = 0",
        "cache.caches.users.max-entries",
    )
    .await;
}

#[cfg(not(feature = "cache-redis"))]
#[tokio::test]
async fn redis_type_without_the_feature_names_cache_type() {
    fails_on("[cache]\ntype = \"redis\"", "cache.type").await;
}

#[cfg(feature = "cache-redis")]
#[tokio::test]
async fn redis_type_without_a_connection_names_cache_type() {
    runner("[cache]\ntype = \"redis\"")
        .run_failing(|view| {
            let report = view.error().analysis().expect("a report").to_string();
            assert!(
                report.contains(
                    "`cache.type` is not usable (`redis` needs a `redis` table and \
                     `RedisAutoConfiguration`)"
                ),
                "{report}"
            );
            assert!(!report.contains("redis.url"), "{report}");
        })
        .await;
    fails_on("[cache]\ntype = \"redis\"", "cache.type").await;
}

/// The Redis auto-configuration is listed last on purpose: the connection must still be there.
/// The server of a closed port is not asked before a cache is used.
#[cfg(feature = "cache-redis")]
#[tokio::test]
async fn redis_type_uses_the_redis_connection() {
    let manager = manager(
        runner(
            "[cache]\ntype = \"redis\"\n[redis]\nurl = \"redis://127.0.0.1:1\"\n\
             connect-on-startup = false",
        )
        .auto_configuration::<oxbloom_boot::RedisAutoConfiguration>(),
    )
    .await;
    let users = manager.cache("users").unwrap();
    assert_eq!(users.get::<String>(&1).await, Err(CacheError::Store));
}

#[test]
fn properties_are_listed() {
    let keys: Vec<_> = CacheAutoConfiguration::properties()
        .iter()
        .map(|p| p.key)
        .collect();
    let expected: Vec<_> = oxbloom_cache::PROPERTIES.iter().map(|p| p.0).collect();
    assert_eq!(keys, expected);
}
