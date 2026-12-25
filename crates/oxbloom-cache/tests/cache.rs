//! `Cache` and `CacheManager`.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use oxbloom_cache::{
    Cache, CacheError, CacheManager, CacheOverride, CacheSettings, CacheStore, MemoryStore,
    NoopStore,
};
use serde::{Deserialize, Serialize};

fn manager(store: Arc<dyn CacheStore>) -> CacheManager {
    CacheManager::new(store, &CacheSettings::default())
}

fn cache(store: Arc<dyn CacheStore>) -> Cache {
    manager(store).cache("users").unwrap()
}

fn memory() -> Cache {
    cache(Arc::new(MemoryStore::new(100)))
}

async fn load(cache: &Cache, key: u64, value: &str, runs: &AtomicUsize) -> String {
    cache
        .get_or_load(&key, async {
            runs.fetch_add(1, Ordering::SeqCst);
            Ok::<_, String>(value.to_string())
        })
        .await
        .unwrap()
}

/// A store whose lookups or writes fail, counting the writes.
struct Broken {
    get_fails: bool,
    puts: AtomicUsize,
}

#[async_trait]
impl CacheStore for Broken {
    async fn get(&self, _: &str, _: &str) -> Result<Option<Vec<u8>>, CacheError> {
        if self.get_fails {
            Err(CacheError::Store)
        } else {
            Ok(None)
        }
    }
    async fn put(&self, _: &str, _: &str, _: Vec<u8>, _: Duration) -> Result<(), CacheError> {
        self.puts.fetch_add(1, Ordering::SeqCst);
        Err(CacheError::Store)
    }
    async fn remove(&self, _: &str, _: &str) -> Result<(), CacheError> {
        Err(CacheError::Store)
    }
    async fn clear(&self, _: &str) -> Result<(), CacheError> {
        Err(CacheError::Store)
    }
}

#[tokio::test]
async fn get_put_evict_and_clear() {
    let cache = memory();
    assert_eq!(cache.name(), "users");
    assert_eq!(cache.get::<String>("a").await.unwrap(), None);
    cache.put("a", "ann").await.unwrap();
    cache.put("b", "bob").await.unwrap();
    assert_eq!(
        cache.get::<String>("a").await.unwrap().as_deref(),
        Some("ann")
    );
    cache.evict("a").await.unwrap();
    assert_eq!(cache.get::<String>("a").await.unwrap(), None);
    cache.clear().await.unwrap();
    assert_eq!(cache.get::<String>("b").await.unwrap(), None);
}

#[tokio::test]
async fn tuple_keys_work() {
    let cache = memory();
    cache.put(&("a", 1), &10).await.unwrap();
    cache.put(&("a", 2), &20).await.unwrap();
    assert_eq!(cache.get::<i32>(&("a", 1)).await.unwrap(), Some(10));
    assert_eq!(cache.get::<i32>(&("a", 2)).await.unwrap(), Some(20));
}

#[tokio::test]
async fn hit_does_not_run_the_loader() {
    let cache = memory();
    let runs = AtomicUsize::new(0);
    assert_eq!(load(&cache, 1, "ann", &runs).await, "ann");
    assert_eq!(load(&cache, 1, "bob", &runs).await, "ann");
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn loader_error_is_returned_and_not_stored() {
    let cache = memory();
    let result = cache
        .get_or_load(&1, async { Err::<String, _>("boom") })
        .await;
    assert_eq!(result, Err("boom"));
    assert_eq!(cache.get::<String>(&1).await.unwrap(), None);
}

#[tokio::test]
async fn broken_store_still_loads() {
    let store = Arc::new(Broken {
        get_fails: true,
        puts: AtomicUsize::new(0),
    });
    let cache = cache(store.clone());
    let runs = AtomicUsize::new(0);
    assert_eq!(load(&cache, 1, "ann", &runs).await, "ann");
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(store.puts.load(Ordering::SeqCst), 0);
    assert_eq!(cache.get::<String>(&1).await, Err(CacheError::Store));
    assert_eq!(cache.put(&1, "a").await, Err(CacheError::Store));
    assert_eq!(cache.evict(&1).await, Err(CacheError::Store));
    assert_eq!(cache.clear().await, Err(CacheError::Store));
}

#[tokio::test]
async fn failed_put_returns_the_value() {
    let store = Arc::new(Broken {
        get_fails: false,
        puts: AtomicUsize::new(0),
    });
    let cache = cache(store.clone());
    let runs = AtomicUsize::new(0);
    assert_eq!(load(&cache, 1, "ann", &runs).await, "ann");
    assert_eq!(store.puts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn wrong_shape_is_a_miss_and_overwritten() {
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct User {
        name: String,
    }
    let cache = memory();
    cache.put(&1, "just a string").await.unwrap();
    assert_eq!(cache.get::<User>(&1).await.unwrap(), None);
    let ann = || User { name: "ann".into() };
    let loaded = cache.get_or_load(&1, async { Ok::<_, ()>(ann()) }).await;
    assert_eq!(loaded, Ok(ann()));
    assert_eq!(cache.get::<User>(&1).await.unwrap(), Some(ann()));
}

#[tokio::test]
async fn unserializable_key_or_value() {
    // JSON has only string keys, so a map with a list key cannot be serialized.
    let bad = std::collections::BTreeMap::from([(vec![1], 1)]);
    let cache = memory();
    assert_eq!(cache.put(&bad, &1).await, Err(CacheError::Key));
    assert_eq!(cache.put(&1, &bad).await, Err(CacheError::Value));
    assert_eq!(cache.get::<i32>(&bad).await, Err(CacheError::Key));
    assert_eq!(cache.evict(&bad).await, Err(CacheError::Key));
    let loaded = cache.get_or_load(&bad, async { Ok::<_, ()>(1) }).await;
    assert_eq!(loaded, Ok(1));
    let loaded = cache
        .get_or_load(&2, async { Ok::<_, ()>(bad.clone()) })
        .await;
    assert_eq!(loaded, Ok(bad.clone()));
}

#[test]
fn bad_name_is_refused() {
    let manager = manager(Arc::new(NoopStore));
    for name in ["", "a b", "a:b", "a*", "a?", "[a]", "a/b", "ü"] {
        assert_eq!(manager.cache(name).unwrap_err(), CacheError::Name, "{name}");
    }
    assert_eq!(
        manager.cache("Users_v2.by-id").unwrap().name(),
        "Users_v2.by-id"
    );
}

#[tokio::test]
async fn noop_store_always_loads() {
    let cache = cache(Arc::new(NoopStore));
    let runs = AtomicUsize::new(0);
    assert_eq!(load(&cache, 1, "ann", &runs).await, "ann");
    assert_eq!(load(&cache, 1, "bob", &runs).await, "bob");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    cache.put(&1, "a").await.unwrap();
    assert_eq!(cache.get::<String>(&1).await.unwrap(), None);
    cache.evict(&1).await.unwrap();
    cache.clear().await.unwrap();
}

#[tokio::test]
async fn the_time_to_live_of_a_cache_override_applies() {
    let mut settings = CacheSettings::default();
    settings.caches.insert(
        "short".into(),
        CacheOverride {
            ttl: Some(Duration::from_millis(20)),
            max_entries: None,
        },
    );
    let manager = CacheManager::new(Arc::new(MemoryStore::new(10)), &settings);
    let (short, long) = (
        manager.cache("short").unwrap(),
        manager.cache("long").unwrap(),
    );
    short.put(&1, &1).await.unwrap();
    long.put(&1, &1).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(short.get::<i32>(&1).await.unwrap(), None);
    assert_eq!(long.get::<i32>(&1).await.unwrap(), Some(1));
}

#[tokio::test]
async fn debug_shows_no_key_or_value() {
    let store = Arc::new(MemoryStore::new(10));
    let manager = manager(store.clone());
    let cache = manager.cache("users").unwrap();
    cache.put("secret-key", "secret-value").await.unwrap();
    let raw = format!("{:?}", "secret-value".as_bytes());
    for text in [
        format!("{cache:?}"),
        format!("{manager:?}"),
        format!("{store:?}"),
    ] {
        assert!(!text.contains("secret"), "{text}");
        assert!(!text.contains(raw.trim_matches(['[', ']'])), "{text}");
    }
    assert!(format!("{cache:?}").contains("users"));
}

/// The futures are `Send` although the key is not `Sync` and the value is not `Sync`: the key is
/// serialized before the future exists, and no reference to a value is held across an await.
#[tokio::test]
async fn futures_are_send() {
    fn send<T: Send>(future: T) -> T {
        future
    }
    #[derive(Serialize, Deserialize)]
    struct NotSync(Cell<u8>);

    let cache = memory();
    let key = NotSync(Cell::new(1));
    let value = NotSync(Cell::new(2));
    send(cache.put(&key, &value)).await.unwrap();
    send(cache.get::<NotSync>(&key)).await.unwrap();
    send(cache.get_or_load(&key, async { Ok::<_, ()>(NotSync(Cell::new(3))) }))
        .await
        .ok()
        .unwrap();
    send(cache.evict(&key)).await.unwrap();
    send(cache.clear()).await.unwrap();

    // The future does not borrow the key.
    let future = {
        let key = String::from("gone");
        cache.get_or_load(&key, async { Ok::<_, ()>(1) })
    };
    assert_eq!(future.await, Ok(1));
    let future = {
        let key = String::from("gone");
        cache.evict(&key)
    };
    assert_eq!(future.await, Ok(()));
}
