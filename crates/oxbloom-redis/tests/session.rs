//! The session store against a server that accepts TCP and never answers.

#![cfg(feature = "session")]

use std::future::Future;
use std::net::TcpListener;
use std::time::{Duration, Instant, SystemTime};

use oxbloom_config::Config;
use oxbloom_redis::{RedisClient, RedisSessionStore, RedisSettings};
use oxbloom_security::{SessionData, SessionError, SessionStore};

async fn fails_in_time<T: std::fmt::Debug>(call: impl Future<Output = Result<T, SessionError>>) {
    let start = Instant::now();
    assert_eq!(call.await.unwrap_err(), SessionError::Store);
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn silent_server_gives_store_error_in_time() {
    // Never accepted: the kernel completes the handshake and nothing answers.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    // The connection waits far longer than the store, so the limit of the store is tested.
    let text = format!(
        "[redis]\nurl = \"redis://127.0.0.1:{}\"\ncommand-timeout = \"30s\"",
        listener.local_addr().unwrap().port()
    );
    let settings = RedisSettings::from_config(&Config::from_str(&text).unwrap()).unwrap();
    let client = RedisClient::build(&settings, None).unwrap();
    let store = RedisSessionStore::new(client.connection(), "p:", Duration::from_millis(200));
    let data = SessionData::new(SystemTime::now());
    let ttl = Duration::from_secs(60);

    fails_in_time(store.load("a")).await;
    fails_in_time(store.save("a", &data, ttl)).await;
    fails_in_time(store.update("a", &data, ttl)).await;
    fails_in_time(store.delete("a")).await;
    fails_in_time(store.rotate("a", "b")).await;
    // A ttl of zero deletes, which needs the server too.
    fails_in_time(store.save("a", &data, Duration::ZERO)).await;
    fails_in_time(store.update("a", &data, Duration::ZERO)).await;
    let debug = format!("{store:?}");
    assert!(!debug.contains("127.0.0.1"), "{debug}");
}
