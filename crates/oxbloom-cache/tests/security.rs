//! `#[cacheable]` and `#[cache_evict]` on methods of a `#[method_security]` impl: a hit skips no
//! check, a filtered value is never stored, and a denied caller evicts nothing.
#![deny(warnings)]

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use oxbloom_cache::{Cache, CacheManager, CacheSettings, MemoryStore, cache_evict, cacheable};
use oxbloom_security::{
    AccessDenied, Authentication, GrantedAuthority, SecurityContext, method_security,
};
use oxbloom_web::{App, HttpError, HttpMethod, Request, controller};

fn cache() -> Cache {
    CacheManager::new(Arc::new(MemoryStore::new(100)), &CacheSettings::default())
        .cache("notes")
        .unwrap()
}

/// Runs `future` as `name`; the caller `ada` has the role `ADMIN`.
async fn by<F: Future>(name: &str, future: F) -> F::Output {
    let role = (name == "ada").then(|| GrantedAuthority::new("ROLE_ADMIN"));
    let context = SecurityContext::authenticated(Authentication::new(name, role));
    SecurityContext::scope(context, future).await
}

/// True when the text starts with the name of the caller.
fn owns(auth: Option<&Authentication>, text: &str) -> bool {
    auth.is_some_and(|a| text.starts_with(a.principal()))
}

struct Notes {
    cache: Cache,
    runs: AtomicU32,
}

impl Notes {
    fn new() -> Self {
        Self {
            cache: cache(),
            runs: AtomicU32::new(0),
        }
    }

    fn runs(&self) -> u32 {
        self.runs.load(Ordering::SeqCst)
    }

    async fn stored(&self, key: &str) -> bool {
        self.cache.get::<u32>(key).await.unwrap().is_some()
    }
}

#[method_security]
impl Notes {
    #[pre_authorize(role = "ADMIN")]
    #[cacheable(cache = self.cache, key = id)]
    async fn rule_first(&self, id: u64) -> Result<u64, AccessDenied> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Ok(id)
    }

    #[cacheable(cache = self.cache, key = id)]
    #[pre_authorize(role = "ADMIN")]
    async fn cache_first(&self, id: u64) -> Result<u64, AccessDenied> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Ok(id)
    }

    #[oxbloom_cache::cacheable(cache = self.cache, key = id)]
    #[oxbloom_security::pre_authorize(role = "ADMIN")]
    async fn with_paths(&self, id: u64) -> Result<u64, AccessDenied> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Ok(id)
    }

    #[::oxbloom_cache::cacheable(cache = self.cache, key = id)]
    #[::oxbloom_security::pre_authorize(role = "ADMIN")]
    async fn with_global_paths(&self, id: u64) -> Result<u64, AccessDenied> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Ok(id)
    }

    /// The parameter is moved by the body, and `return` leaves only the body.
    #[post_authorize(custom = owns(returned))]
    #[cacheable(cache = self.cache, key = (owner, "note"))]
    async fn note(&self, owner: String) -> Result<String, AccessDenied> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        if owner.is_empty() {
            return Ok(owner);
        }
        Ok(owner + ": hello")
    }

    #[cacheable(cache = self.cache, key = "all")]
    #[post_filter(custom = owns)]
    async fn all(&self) -> Result<Vec<String>, AccessDenied> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Ok(vec!["bob 1".into(), "eve 1".into(), "bob 2".into()])
    }

    #[pre_filter(arg = names, custom = owns)]
    #[cacheable(cache = self.cache, key = ("some", &names))]
    async fn some(&self, names: Vec<String>) -> Result<Vec<String>, AccessDenied> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Ok(names)
    }

    #[cache_evict(cache = self.cache, key = "a")]
    #[pre_authorize(role = "ADMIN")]
    #[oxbloom_cache::cache_evict(cache = self.cache, key = "b")]
    async fn delete(&self) -> Result<(), AccessDenied> {
        Ok(())
    }

    #[pre_authorize(role = "ADMIN")]
    #[cache_evict(cache = self.cache, all_entries)]
    async fn wipe(&self) -> Result<(), AccessDenied> {
        Ok(())
    }

    /// Not secured, so its cache attribute expands on its own.
    #[cacheable(cache = self.cache, key = "open")]
    async fn open(&self) -> Result<u32, AccessDenied> {
        Ok(self.runs.fetch_add(1, Ordering::SeqCst))
    }
}

#[tokio::test]
async fn hit_is_denied_without_the_role() {
    // One closure cannot return the four different futures, so a macro repeats the checks.
    macro_rules! check {
        ($($method:ident)*) => {$(
            let notes = Notes::new();
            for _ in 0..2 {
                assert_eq!(by("ada", notes.$method(1)).await, Ok(1));
            }
            assert_eq!(notes.runs(), 1);
            assert_eq!(by("bob", notes.$method(1)).await, Err(AccessDenied::Forbidden));
            assert_eq!(notes.$method(1).await, Err(AccessDenied::Unauthenticated));
            assert_eq!(notes.runs(), 1);
        )*};
    }
    check!(rule_first cache_first with_paths with_global_paths);
}

#[tokio::test]
async fn a_denied_caller_fills_no_entry() {
    let notes = Notes::new();
    assert!(by("bob", notes.rule_first(1)).await.is_err());
    assert_eq!(notes.cache.get::<u64>(&1).await.unwrap(), None);
}

#[tokio::test]
async fn post_authorize_runs_on_a_hit() {
    let notes = Notes::new();
    let bob = "bob".to_owned();
    // The denied call runs the body and fills the entry; the check still guards it.
    assert!(by("eve", notes.note(bob.clone())).await.is_err());
    assert_eq!(
        by("bob", notes.note(bob.clone())).await.unwrap(),
        "bob: hello"
    );
    assert!(by("eve", notes.note(bob.clone())).await.is_err());
    assert!(notes.note(bob).await.is_err());
    assert_eq!(notes.runs(), 1);
    assert!(by("bob", notes.note(String::new())).await.is_err());
}

#[tokio::test]
async fn post_filter_result_is_not_what_is_stored() {
    let notes = Notes::new();
    assert_eq!(by("bob", notes.all()).await.unwrap(), ["bob 1", "bob 2"]);
    assert_eq!(by("eve", notes.all()).await.unwrap(), ["eve 1"]);
    assert!(notes.all().await.unwrap().is_empty());
    assert_eq!(notes.runs(), 1);
}

#[tokio::test]
async fn pre_filtered_argument_is_in_the_key() {
    let notes = Notes::new();
    let names = || vec!["bob".to_owned(), "eve".to_owned()];
    assert_eq!(by("bob", notes.some(names())).await.unwrap(), ["bob"]);
    assert_eq!(by("eve", notes.some(names())).await.unwrap(), ["eve"]);
    assert_eq!(by("bob", notes.some(names())).await.unwrap(), ["bob"]);
    assert_eq!(notes.runs(), 2);
}

#[tokio::test]
async fn denied_caller_evicts_nothing() {
    let notes = Notes::new();
    for key in ["a", "b", "c"] {
        notes.cache.put(key, &1).await.unwrap();
    }
    assert!(by("bob", notes.delete()).await.is_err());
    assert!(notes.delete().await.is_err());
    assert!(notes.wipe().await.is_err());
    assert!(notes.stored("a").await && notes.stored("b").await && notes.stored("c").await);

    by("ada", notes.delete()).await.unwrap();
    assert!(!notes.stored("a").await && !notes.stored("b").await && notes.stored("c").await);
    by("ada", notes.wipe()).await.unwrap();
    assert!(!notes.stored("c").await);
}

#[tokio::test]
async fn unsecured_method_of_a_secured_impl_is_cached() {
    let notes = Notes::new();
    assert_eq!(notes.open().await, Ok(0));
    assert_eq!(notes.open().await, Ok(0));
}

struct Outside(Cache);

#[method_security]
#[controller("/notes")]
impl Outside {
    #[get("/{id}")]
    #[cacheable(cache = self.0, key = req.param("id"))]
    #[pre_authorize(role = "ADMIN")]
    async fn show(&self, req: Request) -> Result<String, HttpError> {
        Ok(req.param("id").unwrap_or_default().to_owned())
    }
}

struct Inside(Cache);

#[controller("/notes")]
#[method_security]
impl Inside {
    #[get("/{id}")]
    #[cacheable(cache = self.0, key = req.param("id"))]
    #[pre_authorize(role = "ADMIN")]
    async fn show(&self, req: Request) -> Result<String, HttpError> {
        Ok(req.param("id").unwrap_or_default().to_owned())
    }
}

#[tokio::test]
async fn controller_handlers_are_denied_on_a_hit() {
    for routes in [
        Arc::new(Outside(cache())).routes(),
        Arc::new(Inside(cache())).routes(),
    ] {
        let app = App::new().routes(routes).unwrap();
        let get = || app.handle(Request::new(HttpMethod::Get, "/notes/7"));
        for _ in 0..2 {
            assert_eq!(by("ada", get()).await.status(), 200);
            assert_eq!(by("bob", get()).await.status(), 403);
            assert_eq!(get().await.status(), 401);
        }
    }
}

/// The macro on the `impl` may be spelled in any way: it always expands before the methods.
mod spellings {
    use std::sync::LazyLock;

    use oxbloom_security::method_security as secured;

    use super::*;

    pub struct Renamed(pub Cache);

    #[secured]
    impl Renamed {
        #[pre_authorize(role = "ADMIN")]
        #[cacheable(cache = self.0, key = 1)]
        pub async fn get(&self) -> Result<u32, AccessDenied> {
            Ok(1)
        }
    }

    pub struct Conditional(pub Cache);

    #[cfg_attr(all(), method_security)]
    #[method_security]
    impl Conditional {
        #[cacheable(cache = self.0, key = 1)]
        #[pre_authorize(role = "ADMIN")]
        pub async fn get(&self) -> Result<u32, AccessDenied> {
            Ok(1)
        }
    }

    static SHARED: LazyLock<Cache> = LazyLock::new(cache);

    /// The attributes come from the fragments of a macro. `self` cannot, so the cache is a static.
    pub struct Fragments;

    macro_rules! fragments {
        ($cache:meta, $rule:meta) => {
            #[method_security]
            impl Fragments {
                #[$cache]
                #[$rule]
                pub async fn get(&self) -> Result<u32, AccessDenied> {
                    Ok(1)
                }
            }
        };
    }
    fragments!(
        cacheable(cache = SHARED, key = 1),
        pre_authorize(role = "ADMIN")
    );
}

#[tokio::test]
async fn spellings_of_method_security_keep_the_checks() {
    macro_rules! check {
        ($($bean:expr,)*) => {$(
            let bean = $bean;
            assert_eq!(by("ada", bean.get()).await, Ok(1));
            assert_eq!(by("bob", bean.get()).await, Err(AccessDenied::Forbidden));
        )*};
    }
    check!(
        spellings::Renamed(cache()),
        spellings::Conditional(cache()),
        spellings::Fragments,
    );
}
