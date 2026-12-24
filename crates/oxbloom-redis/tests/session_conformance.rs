//! The `SessionStore` contract against a real Redis server, `OXBLOOM_TEST_REDIS_URL`.
//!
//! `make test-db` starts the server of `compose.test.yaml` and runs these tests. Every test
//! uses its own key prefix.

#![cfg(feature = "session")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use oxbloom_config::Config;
use oxbloom_redis::{RedisClient, RedisConnection, RedisSessionStore, RedisSettings, redis};
use oxbloom_security::{SessionData, SessionStore};

const TTL: Duration = Duration::from_secs(60);
const ROUNDS: usize = 200;

struct Server {
    store: RedisSessionStore,
    connection: RedisConnection,
    prefix: String,
}

impl Server {
    fn start() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let url = std::env::var("OXBLOOM_TEST_REDIS_URL")
            .expect("set OXBLOOM_TEST_REDIS_URL to run the Redis conformance tests");
        let config = Config::from_str(&format!("[redis]\nurl = \"{url}\"")).unwrap();
        let settings = RedisSettings::from_config(&config).unwrap();
        let client = RedisClient::build(&settings, None).unwrap();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let prefix = format!(
            "oxbloom-test:{}:{}:{}:",
            std::process::id(),
            nanos.as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let store = RedisSessionStore::new(client.connection(), &prefix, client.command_timeout());
        Self {
            store,
            connection: client.connection(),
            prefix,
        }
    }

    /// The remaining lifetime of the key of `id` in milliseconds; -1 without expiry, -2
    /// without a key.
    async fn pttl(&self, id: &str) -> i64 {
        redis::cmd("PTTL")
            .arg(format!("{}{id}", self.prefix))
            .query_async(&mut self.connection.clone())
            .await
            .unwrap()
    }

    async fn run(&self, command: &str, id: &str, args: &[&str]) {
        redis::cmd(command)
            .arg(format!("{}{id}", self.prefix))
            .arg(args)
            .exec_async(&mut self.connection.clone())
            .await
            .unwrap();
    }
}

/// Session data with whole milliseconds, which is what the store keeps.
fn data(user: &str) -> SessionData {
    let created = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
    let mut data = SessionData::from_parts(
        Default::default(),
        created,
        created + Duration::from_millis(4_567),
    );
    data.values_mut()
        .insert("user".to_owned(), serde_json::json!(user));
    data
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_save_then_load() {
    let server = Server::start();
    server.store.save("a", &data("alice"), TTL).await.unwrap();
    assert_eq!(server.store.load("a").await.unwrap(), Some(data("alice")));
    let left = server.pttl("a").await;
    assert!((50_000..=60_000).contains(&left), "{left}");
    server.store.save("a", &data("bob"), TTL).await.unwrap();
    assert_eq!(server.store.load("a").await.unwrap(), Some(data("bob")));
    // A lifetime without limit still gives a key that the server accepts.
    server
        .store
        .save("max", &data("alice"), Duration::MAX)
        .await
        .unwrap();
    assert!(server.pttl("max").await > 0);
    server.store.delete("a").await.unwrap();
    server.store.delete("max").await.unwrap();
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_missing_is_none() {
    let server = Server::start();
    assert_eq!(server.store.load("nobody").await.unwrap(), None);
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_expires_after_ttl() {
    let server = Server::start();
    let ttl = Duration::from_millis(200);
    server.store.save("a", &data("alice"), ttl).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(server.store.load("a").await.unwrap(), None);
    assert!(!server.store.update("a", &data("alice"), TTL).await.unwrap());
    assert!(!server.store.rotate("a", "b").await.unwrap());
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_update_missing_writes_nothing() {
    let server = Server::start();
    assert!(!server.store.update("a", &data("alice"), TTL).await.unwrap());
    assert_eq!(server.pttl("a").await, -2);
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_update_restarts_ttl() {
    let server = Server::start();
    let short = Duration::from_secs(5);
    server.store.save("a", &data("alice"), short).await.unwrap();
    assert!(server.store.update("a", &data("bob"), TTL).await.unwrap());
    assert!(server.pttl("a").await > 50_000);
    assert_eq!(server.store.load("a").await.unwrap(), Some(data("bob")));
    server.store.delete("a").await.unwrap();
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_delete_unknown_is_ok() {
    let server = Server::start();
    server.store.delete("nobody").await.unwrap();
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_rotate_keeps_data_and_ttl() {
    let server = Server::start();
    server.store.save("old", &data("alice"), TTL).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    // The second rotation finds the script already cached by the server.
    assert!(server.store.rotate("old", "mid").await.unwrap());
    assert!(server.store.rotate("mid", "new").await.unwrap());
    assert_eq!(server.store.load("old").await.unwrap(), None);
    assert_eq!(server.store.load("new").await.unwrap(), Some(data("alice")));
    let left = server.pttl("new").await;
    assert!((50_000..=59_960).contains(&left), "{left}");
    server.store.delete("new").await.unwrap();
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_rotate_missing_is_false() {
    let server = Server::start();
    assert!(!server.store.rotate("old", "new").await.unwrap());
    assert_eq!(server.pttl("new").await, -2);
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_delete_racing_update_never_revives() {
    let server = Server::start();
    for round in 0..ROUNDS {
        let id = round.to_string();
        server.store.save(&id, &data("alice"), TTL).await.unwrap();
        let other = data("bob");
        let update = server.store.update(&id, &other, TTL);
        let delete = server.store.delete(&id);
        // Both orders: the first future of `join!` is usually sent first.
        if round % 2 == 0 {
            let (updated, deleted) = tokio::join!(update, delete);
            updated.unwrap();
            deleted.unwrap();
        } else {
            let (deleted, updated) = tokio::join!(delete, update);
            updated.unwrap();
            deleted.unwrap();
        }
        assert_eq!(server.store.load(&id).await.unwrap(), None, "{round}");
    }
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_delete_racing_rotate_never_revives() {
    let server = Server::start();
    for round in 0..ROUNDS {
        let (old, new) = (format!("old{round}"), format!("new{round}"));
        server.store.save(&old, &data("alice"), TTL).await.unwrap();
        let rotate = server.store.rotate(&old, &new);
        let delete = server.store.delete(&old);
        let rotated = if round % 2 == 0 {
            let (rotated, deleted) = tokio::join!(rotate, delete);
            deleted.unwrap();
            rotated.unwrap()
        } else {
            let (deleted, rotated) = tokio::join!(delete, rotate);
            deleted.unwrap();
            rotated.unwrap()
        };
        // The old id is gone, and the new one exists only when the rotation came first.
        assert_eq!(server.store.load(&old).await.unwrap(), None, "{round}");
        assert_eq!(
            server.store.load(&new).await.unwrap().is_some(),
            rotated,
            "{round}"
        );
        server.store.delete(&new).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_zero_ttl_stores_nothing() {
    let server = Server::start();
    for ttl in [Duration::ZERO, Duration::from_micros(999)] {
        server.store.save("a", &data("alice"), ttl).await.unwrap();
        assert_eq!(server.pttl("a").await, -2);
        // An existing session does not stay.
        server.store.save("a", &data("alice"), TTL).await.unwrap();
        server.store.save("a", &data("bob"), ttl).await.unwrap();
        assert_eq!(server.pttl("a").await, -2);
        server.store.save("a", &data("alice"), TTL).await.unwrap();
        assert!(!server.store.update("a", &data("bob"), ttl).await.unwrap());
        assert_eq!(server.pttl("a").await, -2);
    }
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_foreign_value_loads_as_none() {
    let server = Server::start();
    for value in [
        "not json",
        r#"{"v":2,"created":0,"touched":0,"values":{}}"#,
        r#"{"user":"alice"}"#,
    ] {
        server.run("SET", "a", &[value, "PX", "60000"]).await;
        assert_eq!(server.store.load("a").await.unwrap(), None, "{value}");
    }
    // A key of another type, which `GET` refuses.
    server.run("DEL", "a", &[]).await;
    server.run("LPUSH", "a", &["x"]).await;
    assert_eq!(server.store.load("a").await.unwrap(), None);
    server.run("DEL", "a", &[]).await;
}
