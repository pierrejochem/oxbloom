//! `#[cacheable]` and `#[cache_evict]` without method security.
//!
//! The whole file denies warnings, so the generated code must not cause one.
#![deny(warnings)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use oxbloom_cache::{
    Cache, CacheError, CacheManager, CacheSettings, CacheStore, MemoryStore, cache_evict, cacheable,
};
use serde::{Deserialize, Serialize};

fn cache_on(store: Arc<dyn CacheStore>, name: &str) -> Cache {
    CacheManager::new(store, &CacheSettings::default())
        .cache(name)
        .unwrap()
}

fn cache(name: &str) -> Cache {
    cache_on(Arc::new(MemoryStore::new(100)), name)
}

/// A store that is down.
struct Down;

#[async_trait]
impl CacheStore for Down {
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct User {
    id: u64,
    name: String,
}

struct Users {
    users: Cache,
    lists: Cache,
    tenant: String,
    log: Vec<String>,
    runs: AtomicU32,
}

impl Users {
    fn new() -> Self {
        Self::on(cache("users"), cache("lists"))
    }

    fn on(users: Cache, lists: Cache) -> Self {
        Self {
            users,
            lists,
            tenant: "acme".to_owned(),
            log: Vec::new(),
            runs: AtomicU32::new(0),
        }
    }

    fn ran(&self) -> u32 {
        self.runs.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn runs(&self) -> u32 {
        self.runs.load(Ordering::SeqCst)
    }

    async fn fill(&self) {
        self.users.put(&1, &1).await.unwrap();
        self.users.put(&2, &2).await.unwrap();
        self.lists.put("all", &3).await.unwrap();
    }

    async fn cached(&self, key: u64) -> bool {
        self.users.get::<u64>(&key).await.unwrap().is_some()
    }

    #[cacheable(cache = self.users, key = id)]
    async fn user(&self, id: u64) -> Result<User, String> {
        let name = format!("run {}", self.ran());
        Ok(User { id, name })
    }

    #[cacheable(cache = self.users, key = id)]
    async fn odd(&self, id: u64) -> Result<u64, String> {
        self.ran();
        if id.is_multiple_of(2) {
            Err("even".into())
        } else {
            Ok(id)
        }
    }

    #[cacheable(cache = self.users, key = text)]
    async fn parse(&self, text: &str) -> Result<u32, Box<dyn std::error::Error + Send + Sync>> {
        self.ran();
        if text.is_empty() {
            return Ok(0);
        }
        if text == "-" {
            return Err("no number".into());
        }
        let number = text.parse::<u32>()?;
        Ok(number)
    }

    #[cacheable(cache = self.users, key = "one")]
    async fn one_line(&self) -> Result<u32, String> {
        Ok(1)
    }

    #[cacheable(cache = self.users, key = (self.tenant, owner, 7 + 1))]
    async fn consume(&self, owner: String) -> Result<Vec<u8>, String> {
        self.ran();
        Ok(owner.into_bytes())
    }

    #[cacheable(cache = self.users, key = owner)]
    async fn consume_whole(&self, owner: String) -> Result<Vec<u8>, String> {
        self.ran();
        Ok(owner.into_bytes())
    }

    /// The key borrows from what the body changes.
    #[cacheable(cache = self.users, key = (self.tenant.as_str(), name.trim(), [first, "x"]))]
    async fn rename(&mut self, mut name: String, first: &str) -> Result<String, String> {
        self.ran();
        self.tenant.push('!');
        name.push('?');
        self.log.push(name.clone());
        Ok(format!("{name}{first}"))
    }

    #[cacheable(cache = self.users, key = key)]
    async fn generic<K: Serialize, T>(&self, key: K, value: T) -> Result<T, String>
    where
        T: Serialize + serde::de::DeserializeOwned,
    {
        self.ran();
        drop(key);
        Ok(value)
    }

    #[cache_evict(cache = self.users, key = id)]
    async fn delete(&self, id: u64) -> Result<(), String> {
        assert!(self.cached(id).await, "evicted before the body");
        Ok(())
    }

    #[cache_evict(cache = self.users, key = id)]
    async fn fail(&self, id: u64, how: &str) -> Result<(), std::num::ParseIntError> {
        if how == "ok" {
            return Ok(());
        }
        how.parse::<u64>()?;
        assert!(self.cached(id).await);
        "x".parse::<u64>().map(drop)
    }

    #[cache_evict(cache = self.users, all_entries)]
    async fn reload(&self) -> Result<(), String> {
        Ok(())
    }

    #[cache_evict(cache = self.users, key = id)]
    #[oxbloom_cache::cache_evict(cache = self.lists, key = "all")]
    async fn change(&self, id: u64) -> Result<u64, String> {
        assert!(self.cached(id).await);
        Ok(id)
    }

    #[cache_evict(cache = self.users, key = (self.tenant, name))]
    async fn consume_and_evict(&mut self, name: String) -> Result<Vec<u8>, String> {
        self.tenant.clear();
        Ok(name.into_bytes())
    }

    /// The result borrows from `self`, with the coercion of the declared type.
    #[cache_evict(cache = self.users, key = name)]
    async fn borrowed(&self, name: &str) -> Result<&str, String> {
        if name.is_empty() {
            return Ok(&self.tenant);
        }
        Ok(&self.tenant)
    }

    #[cache_evict(cache = self.users, key = 1)]
    async fn log_mut(&mut self) -> Result<&mut Vec<String>, String> {
        Ok(&mut self.log)
    }

    #[cache_evict(cache = cache, key = id)]
    async fn elsewhere(cache: &Cache, id: u64) -> Result<(), String> {
        let _ = id;
        Ok(())
    }

    #[cacheable(cache = self.users, key = 1)]
    async fn unfinished(&self) -> Result<u32, String> {
        todo!()
    }
}

#[tokio::test]
async fn hit_skips_the_body() {
    let users = Users::new();
    let first = users.user(1).await.unwrap();
    assert_eq!(users.user(1).await.unwrap(), first);
    assert_eq!(users.runs(), 1);
    assert_eq!(users.user(2).await.unwrap().name, "run 2");
    assert_eq!(users.one_line().await, Ok(1));
}

#[tokio::test]
async fn err_is_not_cached() {
    let users = Users::new();
    for _ in 0..2 {
        assert_eq!(users.odd(2).await, Err("even".to_owned()));
    }
    assert_eq!(users.runs(), 2);
}

#[tokio::test]
async fn question_mark_and_return_still_cache() {
    let users = Users::new();
    for _ in 0..2 {
        assert_eq!(users.parse("").await.unwrap(), 0);
        assert_eq!(users.parse("7").await.unwrap(), 7);
    }
    assert_eq!(users.runs(), 2);
    for _ in 0..2 {
        assert!(users.parse("x").await.is_err());
        assert!(users.parse("-").await.is_err());
    }
    assert_eq!(users.runs(), 6);
}

#[tokio::test]
async fn a_failing_cache_leaves_the_results_alone() {
    let store: Arc<dyn CacheStore> = Arc::new(Down);
    let users = Users::on(cache_on(store.clone(), "users"), cache_on(store, "lists"));
    assert_eq!(users.user(1).await.unwrap().name, "run 1");
    assert_eq!(users.user(1).await.unwrap().name, "run 2");
    assert_eq!(users.reload().await, Ok(()));
    assert_eq!(users.borrowed("a").await, Ok("acme"));
}

#[tokio::test]
async fn evict_after_ok() {
    let users = Users::new();
    users.fill().await;
    users.delete(1).await.unwrap();
    assert!(!users.cached(1).await);
    assert!(users.cached(2).await);
}

#[tokio::test]
async fn evict_after_err() {
    let users = Users::new();
    // The tail, `?` and `return` all pass the eviction.
    for (how, ok) in [("5", false), ("x", false), ("ok", true)] {
        users.fill().await;
        assert_eq!(users.fail(1, how).await.is_ok(), ok);
        assert!(!users.cached(1).await, "{how}");
        assert!(users.cached(2).await);
    }
}

#[tokio::test]
async fn all_entries_clears() {
    let users = Users::new();
    users.fill().await;
    users.reload().await.unwrap();
    assert!(!users.cached(1).await && !users.cached(2).await);
    assert!(users.lists.get::<u64>("all").await.unwrap().is_some());
}

#[tokio::test]
async fn two_evictions_on_one_method() {
    let users = Users::new();
    users.fill().await;
    users.change(1).await.unwrap();
    assert!(!users.cached(1).await && users.cached(2).await);
    assert_eq!(users.lists.get::<u64>("all").await.unwrap(), None);
}

#[tokio::test]
async fn key_may_use_self_and_a_parameter_the_body_moves() {
    let mut users = Users::new();
    for _ in 0..2 {
        assert_eq!(users.consume("ann".into()).await.unwrap(), b"ann");
        assert_eq!(users.consume_whole("bob".into()).await.unwrap(), b"bob");
    }
    assert_eq!(users.runs(), 2);
    // The parts of a tuple are borrowed, which does not change the key.
    let key = ("acme", "ann", 8);
    assert!(users.users.get::<Vec<u8>>(&key).await.unwrap().is_some());

    users.users.put(&("acme", "ann"), &1).await.unwrap();
    users.consume_and_evict("ann".into()).await.unwrap();
    let key = ("acme", "ann");
    assert_eq!(users.users.get::<u8>(&key).await.unwrap(), None);
    assert_eq!(users.tenant, "");
}

#[tokio::test]
async fn key_may_borrow_what_the_body_changes() {
    let mut users = Users::new();
    assert_eq!(users.rename(" ann".into(), "f").await.unwrap(), " ann?f");
    let key = ("acme", "ann", ["f", "x"]);
    let stored = users.users.get::<String>(&key).await.unwrap();
    assert_eq!(stored.as_deref(), Some(" ann?f"));
    assert_eq!(users.tenant, "acme!");

    users.log_mut().await.unwrap().push("more".to_owned());
    assert_eq!(users.log.len(), 2);
    assert_eq!(users.borrowed("").await, Ok("acme!"));
}

#[tokio::test]
async fn generic_methods_and_functions_without_self() {
    let users = Users::new();
    assert_eq!(users.generic("k".to_owned(), 1).await, Ok(1));
    assert_eq!(users.generic("k", 2).await, Ok(1));
    users.fill().await;
    Users::elsewhere(&users.users, 1).await.unwrap();
    assert!(!users.cached(1).await);
}

#[tokio::test]
#[should_panic(expected = "not yet implemented")]
async fn a_diverging_body_compiles() {
    let _ = Users::new().unfinished().await;
}

#[tokio::test]
async fn cached_future_is_send() {
    let users = Arc::new(Users::new());
    users.fill().await;
    let shared = users.clone();
    let task = tokio::spawn(async move {
        shared.consume("ann".into()).await?;
        shared.change(1).await?;
        shared.user(1).await
    });
    assert_eq!(task.await.unwrap().unwrap().id, 1);
}
