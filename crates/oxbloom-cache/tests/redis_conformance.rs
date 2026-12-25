//! The Redis store against a real Redis server, `OXBLOOM_TEST_REDIS_URL`.
//!
//! `make test-db` starts the server of `compose.test.yaml` and runs these tests. Every test
//! uses its own key prefix.

#![cfg(feature = "redis")]

mod store_contract;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use oxbloom_cache::{CacheStore, RedisStore};
use oxbloom_config::Config;
use oxbloom_redis::{RedisClient, RedisConnection, RedisSettings, redis};

const TTL: Duration = Duration::from_secs(60);

fn connection() -> RedisConnection {
    let url = std::env::var("OXBLOOM_TEST_REDIS_URL")
        .expect("set OXBLOOM_TEST_REDIS_URL to run the Redis conformance tests");
    let config = Config::from_str(&format!("[redis]\nurl = \"{url}\"")).unwrap();
    let settings = RedisSettings::from_config(&config).unwrap();
    RedisClient::build(&settings, None).unwrap().connection()
}

/// A key prefix that no other test and no earlier run used.
fn unique() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    format!(
        "oxbloom-test:{}:{}:{}:",
        std::process::id(),
        nanos.as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// The remaining lifetime of `key` in milliseconds; -1 without expiry, -2 without a key.
async fn pttl(connection: &RedisConnection, key: &str) -> i64 {
    redis::cmd("PTTL")
        .arg(key)
        .query_async(&mut connection.clone())
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_cache_contract() {
    store_contract::contract(Arc::new(RedisStore::new(connection(), unique()))).await;
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_clear_spares_a_cache_with_a_longer_name() {
    let store = RedisStore::new(connection(), unique());
    store.put("user", "1", b"a".to_vec(), TTL).await.unwrap();
    store.put("users", "1", b"b".to_vec(), TTL).await.unwrap();
    store.clear("user").await.unwrap();
    assert_eq!(store.get("user", "1").await.unwrap(), None);
    assert_eq!(store.get("users", "1").await.unwrap(), Some(b"b".to_vec()));
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_clear_with_glob_characters_in_the_prefix() {
    let connection = connection();
    let unique = unique();
    let prefix = format!(r"{unique}a*?[x]\:");
    let store = RedisStore::new(connection.clone(), &prefix);
    store.put("users", "1", b"a".to_vec(), TTL).await.unwrap();
    // The unescaped pattern of the cache `users` matches this key of another program.
    let other = format!("{unique}aZZx:users:1");
    redis::cmd("SET")
        .arg(&other)
        .arg("b")
        .arg("PX")
        .arg(60_000)
        .exec_async(&mut connection.clone())
        .await
        .unwrap();
    store.clear("users").await.unwrap();
    assert_eq!(store.get("users", "1").await.unwrap(), None);
    assert!(pttl(&connection, &other).await > 0);
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_clear_removes_more_than_one_scan_page() {
    let store = RedisStore::new(connection(), unique());
    for i in 0..2000 {
        store
            .put("users", &i.to_string(), vec![1], TTL)
            .await
            .unwrap();
    }
    store.clear("users").await.unwrap();
    for i in 0..2000 {
        assert_eq!(store.get("users", &i.to_string()).await.unwrap(), None);
    }
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_entry_has_a_ttl() {
    let connection = connection();
    let prefix = unique();
    let store = RedisStore::new(connection.clone(), &prefix);
    let key = format!("{prefix}users:1");

    store.put("users", "1", b"a".to_vec(), TTL).await.unwrap();
    let left = pttl(&connection, &key).await;
    assert!((50_000..=60_000).contains(&left), "{left}");

    // A lifetime without limit still gives a key that the server accepts.
    store
        .put("users", "1", b"a".to_vec(), Duration::MAX)
        .await
        .unwrap();
    assert!(pttl(&connection, &key).await > 0);

    // Under one millisecond nothing is written and the old entry does not stay.
    for ttl in [Duration::ZERO, Duration::from_micros(999)] {
        store.put("users", "1", b"a".to_vec(), TTL).await.unwrap();
        store.put("users", "1", b"b".to_vec(), ttl).await.unwrap();
        assert_eq!(pttl(&connection, &key).await, -2);
    }
}
