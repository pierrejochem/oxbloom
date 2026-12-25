//! The behaviour every [`CacheStore`] with storage shares.

use std::sync::Arc;
use std::time::Duration;

use oxbloom_cache::CacheStore;

const LONG: Duration = Duration::from_secs(60);

pub async fn contract(store: Arc<dyn CacheStore>) {
    // A missing key is `None`.
    assert_eq!(store.get("users", "1").await.unwrap(), None);

    // Put, then get.
    store
        .put("users", "1", b"ann".to_vec(), LONG)
        .await
        .unwrap();
    assert_eq!(
        store.get("users", "1").await.unwrap(),
        Some(b"ann".to_vec())
    );

    // Overwrite.
    store
        .put("users", "1", b"bob".to_vec(), LONG)
        .await
        .unwrap();
    assert_eq!(
        store.get("users", "1").await.unwrap(),
        Some(b"bob".to_vec())
    );

    // Remove, also of a missing key.
    store.remove("users", "1").await.unwrap();
    assert_eq!(store.get("users", "1").await.unwrap(), None);
    store.remove("users", "1").await.unwrap();
    store.remove("never-used", "1").await.unwrap();

    // An entry expires, and an overwrite takes the new time to live.
    let short = Duration::from_millis(50);
    store
        .put("users", "short", b"x".to_vec(), short)
        .await
        .unwrap();
    store
        .put("users", "shortened", b"x".to_vec(), LONG)
        .await
        .unwrap();
    store
        .put("users", "shortened", b"y".to_vec(), short)
        .await
        .unwrap();
    store
        .put("users", "extended", b"x".to_vec(), short)
        .await
        .unwrap();
    store
        .put("users", "extended", b"y".to_vec(), LONG)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(store.get("users", "short").await.unwrap(), None);
    assert_eq!(store.get("users", "shortened").await.unwrap(), None);
    assert_eq!(
        store.get("users", "extended").await.unwrap(),
        Some(b"y".to_vec())
    );

    // The same key in two caches is separate.
    store.put("user", "7", b"a".to_vec(), LONG).await.unwrap();
    store.put("users", "7", b"b".to_vec(), LONG).await.unwrap();
    assert_eq!(store.get("user", "7").await.unwrap(), Some(b"a".to_vec()));
    assert_eq!(store.get("users", "7").await.unwrap(), Some(b"b".to_vec()));

    // `clear` empties one cache only, and the cache is usable afterwards.
    store.clear("user").await.unwrap();
    store.clear("never-used").await.unwrap();
    assert_eq!(store.get("user", "7").await.unwrap(), None);
    assert_eq!(store.get("users", "7").await.unwrap(), Some(b"b".to_vec()));
    store.put("user", "7", b"c".to_vec(), LONG).await.unwrap();
    assert_eq!(store.get("user", "7").await.unwrap(), Some(b"c".to_vec()));
}
