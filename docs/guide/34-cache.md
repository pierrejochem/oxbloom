# Cache

The crate `oxbloom-cache` lets an application skip repeated slow work, such as a database query or an HTTP call. It offers a cache object and the attributes `#[cacheable]` and `#[cache_evict]`. The entries are kept in memory or in Redis, and the configuration chooses which. This is module M5b. The decisions are in [ADR 0103](../adr/0103-cache.md) and the public items are in the [API reference](../API.md#420-oxbloom-cache).

## Adding it

```toml
# Cargo.toml
oxbloom-boot = { version = "0.1", features = ["cache"] }  # or ["cache-redis"] for Redis
oxbloom-cache = "0.1"                                     # for Cache, CacheManager and the attributes
```

```toml
# application.toml
[cache]
ttl = "5m"
```

Register the auto-configuration with `auto_configurations(oxbloom_boot::auto_configurations())`, or by itself with `.auto_configuration::<CacheAutoConfiguration>()`. It runs only when the `cache` table exists. It registers a `CacheManager` bean, which a component takes in its constructor.

## The cache object

`CacheManager::cache(name)` returns a cheap, cloneable `Cache`. A name holds only ASCII letters, digits, `_`, `.` and `-`.

```rust
let users = manager.cache("users")?;

users.put(&7, "ann").await?;
assert_eq!(users.get::<String>(&7).await?.as_deref(), Some("ann"));
users.evict(&7).await?;
users.clear().await?;

// The result is that of the loader. A failing cache is logged and the loader's value is used.
let name: Result<String, std::io::Error> =
    users.get_or_load(&7, async { Ok("ann".to_string()) }).await;
```

A key is any value that implements `Serialize`, so a tuple works. A value must implement `Serialize` and `DeserializeOwned`. Both are stored as JSON, also in memory, so the two stores behave the same. A stored value that cannot be read as the asked type counts as a miss and is overwritten by `get_or_load`.

`get`, `put`, `evict` and `clear` return a `CacheError`, which has fixed text. `get_or_load` never returns one. It does not store anything after a failed lookup. Callers that miss at the same time each run their loader.

## The attributes

```rust
use oxbloom_cache::{Cache, cache_evict, cacheable};

struct Users {
    users: Cache,
}

impl Users {
    #[cacheable(cache = self.users, key = id)]
    async fn user(&self, id: u64) -> Result<String, std::io::Error> {
        Ok(format!("user {id}"))
    }

    #[cache_evict(cache = self.users, key = id)]
    async fn delete(&self, id: u64) -> Result<(), std::io::Error> {
        Ok(())
    }

    #[cache_evict(cache = self.users, all_entries)]
    async fn reload(&self) -> Result<(), std::io::Error> {
        Ok(())
    }
}
```

Both attributes need an `async` method with a written out `Result` return type. `cache` is required, and so is `key` unless `all_entries` is given: there is no default key. The key is an expression over `self` and the parameters, evaluated before the body.

- `#[cacheable]`: a hit returns `Ok` without running the body. Only `Ok` values are stored.
- `#[cache_evict]`: evicts after the body finished, with `Ok` or with `Err`, because a failed method may have written part of its change. Nothing is evicted when the future is dropped or the body panics. A method can have several of these attributes.

A method cannot have both, and can have only one `#[cacheable]`. A failing cache is logged and never changes the result of the method.

The generated code names the crate `oxbloom_cache`, so do not rename that dependency in `Cargo.toml`.

## With method security

On a method of a `#[method_security]` block the cache is inside the checks, in any order of the attributes.

- `#[pre_authorize]` is the only attribute that combines with `#[cacheable]`. The rule runs on every call, hits included, and a denied caller fills no entry.
- `#[pre_filter]`, `#[post_authorize]` and `#[post_filter]` together with `#[cacheable]` are compile errors. Keys and values are stored as JSON, which leaves out a field marked `#[serde(skip)]`. A cached value has lost such a field, so a rule that runs on the result could decide differently on a hit. Arguments that differ only in such a field give the same key, so one caller could get the value of another.
- `#[cache_evict]` combines with `#[pre_authorize]`, `#[pre_filter]` and `#[post_filter]`. A caller denied by `#[pre_authorize]` evicts nothing.
- `#[post_authorize]` together with `#[cache_evict]` is a compile error. The body, and with it the change, has already run when the rule denies.
- Write the cache attributes directly, as `#[cacheable(..)]` or `#[oxbloom_cache::cacheable(..)]`. Through `cfg_attr` or a renamed import, on a method that is secured, they are a compile error.

To filter or check a cached value, cache it in a method of its own and check in the caller, with a rule that reads only serialized fields.

**The attributes see only the rules written as attributes on the method itself.** This holds for every method with a cache attribute, secured or not, also one that has `#[pre_authorize]`.

- On a hit, a cached method skips every check its body makes: a call to a secured method, a read of the current caller with `SecurityContext::current()` and a check written by hand. Only the rule in `#[pre_authorize]` on the method itself runs.
- An evicting method evicts even when a check inside its body denies, whether that is a call to a secured method or a check written by hand. The denial is only an `Err` of the body. Every caller that the method's own rule admits can therefore evict.

Put the full rule on the method itself.

## What the key must hold

Entries are shared by all methods that use the same cache and the same key, secured or not. An unsecured method can therefore return what a secured one stored. Give each method a cache of its own, or put a constant in the key, such as `key = ("user", id)`.

A key that omits something the value depends on, such as a tenant, a language or the caller, shares the value between callers.

The JSON form is the key, so:

- `None`, NaN and infinity all serialize to `null`, and such keys collide.
- A type without a fixed serialization order, such as a `HashMap`, is unfit as a key.
- A field that serialization skips is not part of the key.

The same applies to values: a hit returns what the JSON form kept. A skipped field comes back with its default.

## Configuration

| Key | Default | Meaning |
|---|---|---|
| `cache.type` | `memory` | `memory`, `redis` or `none` (every lookup misses, nothing is stored). |
| `cache.ttl` | `10m` | The time to live of an entry, at least `1ms`. There is no "forever". |
| `cache.max-entries` | `10000` | The most entries of each cache, memory only, at least 1. |
| `cache.caches.<name>.ttl` | `cache.ttl` | The time to live for one cache. |
| `cache.caches.<name>.max-entries` | `cache.max-entries` | The bound for one cache, memory only. |
| `cache.redis.key-prefix` | `oxbloom:cache:` | A Redis key is this prefix, the cache name, `:` and the serialized key. |

An unknown key or a bad value fails the startup and names the key. A cache name in `cache.caches.<name>` is matched exactly: `[cache.caches.user_list]` has no effect on the cache `user-list`.

With `memory`, each process has its own entries, so an eviction in one instance does not reach the others. A full cache evicts in the background and can refuse a new entry, so a value that was just stored is not certain to be there.

An application's own `dyn CacheStore` bean replaces the store, and boot then builds none. An application's own `CacheManager` bean replaces the manager, but it does **not** stop boot from building the store of `cache.type`. So `cache.type = "redis"` still needs the `redis` table then.

## Redis

```toml
[redis]
url = "redis://app:secret@cache:6379/0"

[cache]
type = "redis"
```

This needs the boot feature `cache-redis` and a `redis` table. The store uses the `RedisConnection` bean of [Redis](33-redis.md#redis), so register `RedisAutoConfiguration` too, which `auto_configurations()` does. Without the feature, the table or that auto-configuration, the startup fails with a report that names `cache.type`.

**Set a key prefix for each application.** The default `cache.redis.key-prefix` is the same for every application. Two applications on one server then share the entries of equal cache names, and `clear` or an eviction in one removes the entries of the other. Choose a prefix that is not the beginning of another prefix in use on that server, the prefixes of session stores included. For example, with `key-prefix = "oxbloom:"` and a cache named `session`, `clear` deletes `oxbloom:session:*`, which is every login session stored under the default `redis.session.key-prefix`.

```toml
[cache.redis]
key-prefix = "shop:cache:"
```

- During an outage, a `#[cacheable]` method or `get_or_load` waits up to `redis.command-timeout` for the lookup and then runs. If the outage starts while the body runs, storing the value adds one more such wait. An eviction waits up to that limit for each `#[cache_evict]` attribute, so a method with three can wait up to three times it. `clear` and `all_entries` have no limit for the whole run, only one for each `SCAN` page and each `UNLINK`.
- Whoever can write to the server can change what your methods return. Use an ACL user, `rediss://` and a private network. The ACL user needs `GET`, `SET` and `UNLINK` on the keys that start with the prefix, `PING` for the checks of the connection, and `SELECT` with a database number other than 0 in the URL. Grant `SCAN` only when the application uses `clear` or `all_entries`.
- **`SCAN` is not limited by key patterns.** A user who may run it can list every key name on the server. The session store puts the plain session id in the key name, so such a cache user can read the session ids of another application and take over its sessions. Do not share the server with the sessions of another application unless you trust this application, and everyone who holds its Redis credentials, with them.
- `clear` and `all_entries` scan the database for the keys of one cache. This takes time on a large database, and entries written while it runs can survive.

## Stale entries

- A missed or failed eviction, for example during a Redis outage or with a cancelled method, leaves a stale entry until its time to live ends. This is why every entry has one.
- A load that started before an eviction can store the old value after it. The time to live bounds this too.
- A type that changes between two deployments can read an old value wrongly without an error. Change the cache name or the prefix then.

## Logs

No key, value, URL, password or Redis error text appears in a log line, an error or `Debug` output of the cache. A warning names the cache and uses fixed text.

## Not in this slice

`#[cache_put]`, loading a missing key only once for concurrent callers, hit and miss metrics, an actuator endpoint, a two-level cache, caching of HTTP responses and attributes on synchronous methods.
