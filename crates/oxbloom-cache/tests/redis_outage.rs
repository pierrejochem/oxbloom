//! A Redis server that does not answer must not hold a cached call without bound.

#![cfg(feature = "redis")]

use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxbloom_cache::{CacheError, CacheManager, CacheSettings, RedisStore};
use oxbloom_config::Config;
use oxbloom_redis::{RedisClient, RedisSettings};

#[tokio::test]
async fn get_or_load_against_a_silent_server_returns_the_loaded_value_in_time() {
    // The kernel completes the handshake; nothing ever reads or answers.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = Config::from_str(&format!(
        "[redis]\nurl = \"redis://127.0.0.1:{port}\"\ncommand-timeout = \"200ms\""
    ))
    .unwrap();
    let client = RedisClient::build(&RedisSettings::from_config(&config).unwrap(), None).unwrap();
    let store = Arc::new(RedisStore::new(client.connection(), "app:"));
    let users = CacheManager::new(store, &CacheSettings::default())
        .cache("users")
        .unwrap();

    let start = Instant::now();
    let value = users
        .get_or_load(&1, async { Ok::<_, CacheError>("ann".to_string()) })
        .await;
    let elapsed = start.elapsed();
    assert_eq!(value, Ok("ann".to_string()));
    // The lookup waits for the command timeout, and nothing is stored after it failed.
    assert!(elapsed >= Duration::from_millis(200), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");

    // The other operations fail in time too, with no text of the server or the URL.
    assert_eq!(users.clear().await, Err(CacheError::Store));
    assert_eq!(users.evict(&1).await, Err(CacheError::Store));
}
