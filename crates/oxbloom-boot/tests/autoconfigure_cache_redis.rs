//! `CacheAutoConfiguration` with `cache.type = "redis"` against a real server. Ignored by
//! default; `make test-db` runs it.

#![cfg(feature = "cache-redis")]

use std::sync::{Arc, Mutex};

use oxbloom_boot::{CacheAutoConfiguration, RedisAutoConfiguration};
use oxbloom_cache::{Cache, CacheManager};
use oxbloom_test::{ContextRunner, TestRedis};

/// The cache `users` of one application instance.
async fn users(config: &str) -> Cache {
    let found = Arc::new(Mutex::new(None));
    let slot = found.clone();
    ContextRunner::new()
        .config_str(config)
        .auto_configuration::<CacheAutoConfiguration>()
        .auto_configuration::<RedisAutoConfiguration>()
        .run(move |view| {
            let manager = view.get::<CacheManager>().unwrap();
            *slot.lock().unwrap() = Some(manager.cache("users").unwrap());
        })
        .await;
    let users = found.lock().unwrap().take();
    users.expect("a cache")
}

#[tokio::test]
#[ignore = "needs Redis: run `make test-db`"]
async fn redis_conformance_two_instances_share_a_cache() {
    let server = TestRedis::from_env();
    // Below the prefix of the test, so `close` deletes the entries.
    let config = format!(
        "{}[cache]\ntype = \"redis\"\nredis.key-prefix = \"{}cache:\"\n",
        server.config_snippet(),
        server.key_prefix()
    );
    let first = users(&config).await;
    let second = users(&config).await;

    first.put(&1, "ann").await.unwrap();
    assert_eq!(
        second.get::<String>(&1).await.unwrap().as_deref(),
        Some("ann")
    );
    second.evict(&1).await.unwrap();
    assert_eq!(first.get::<String>(&1).await.unwrap(), None);

    server.close().await;
}
