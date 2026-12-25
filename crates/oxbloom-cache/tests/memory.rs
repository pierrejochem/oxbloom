//! The memory store against the store contract, and its size bound.

mod store_contract;

use std::sync::Arc;
use std::time::Duration;

use oxbloom_cache::{CacheStore, MemoryStore};

#[tokio::test]
async fn memory_store_keeps_the_contract() {
    store_contract::contract(Arc::new(MemoryStore::new(1000))).await;
}

async fn count(store: &MemoryStore, cache: &str) -> usize {
    let mut found = 0;
    for i in 0..100 {
        if store.get(cache, &i.to_string()).await.unwrap().is_some() {
            found += 1;
        }
    }
    found
}

#[tokio::test]
async fn max_entries_bounds_a_cache() {
    let store = MemoryStore::new(10).with_max_entries("large", 1000);
    for i in 0..100 {
        for cache in ["small", "large"] {
            store
                .put(cache, &i.to_string(), vec![1], Duration::from_secs(60))
                .await
                .unwrap();
        }
    }
    // `moka` evicts in the background of later calls, so wait for it.
    let mut small = count(&store, "small").await;
    for _ in 0..50 {
        if small <= 10 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        small = count(&store, "small").await;
    }
    assert!((1..=10).contains(&small), "{small}");
    assert_eq!(count(&store, "large").await, 100);
}
