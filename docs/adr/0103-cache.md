# ADR 0103: The cache is `oxbloom-cache`, a cache object with two attributes over a byte store, in memory on `moka` or in Redis

- **Status:** Accepted
- **Date:** 2026-12-25
- **Source:** the cache design spec `2026-12-25-cache-design.md` (a local file, not linked), its plan `2026-12-25-cache.md` and the implementation of that plan

## Context

An application repeats slow work, such as database queries and HTTP calls. It should be able to cache the results without hand-written code, and move from a cache in one process to a shared one by configuration alone. A cache is also a way around a check: a hit does not run the method.

## Decision

**A cache object, with attributes on top.** `CacheManager` hands out named `Cache` handles. `#[cacheable]` and `#[cache_evict]` are built on the object and apply only to `async` methods that return a `Result`. There is no default key, so two methods do not collide by accident. The object alone was rejected: people expect the attributes from a cache abstraction.

**Both stores hold bytes, as JSON.** Memory and Redis behave the same, at the cost of serialization in memory. Storing objects in memory was rejected because behaviour would differ between the stores. The `cached` crate was rejected: it does not fit Oxbloom's configuration, beans or Redis connection.

**The stores.** `MemoryStore` uses `moka`, one bounded cache for each name, with a time to live for each entry. `RedisStore`, behind the feature `redis`, uses the `RedisConnection` of `oxbloom-redis`. `NoopStore` stores nothing. Every entry has a time to live, because an eviction can fail.

**A failing cache does not fail a request.** `get_or_load` and the attributes log a failure with the cache name and fixed text and go on without the cache. The explicit methods of `Cache` return a `CacheError` with fixed text.

**Authorization is never skipped by a declared rule.** On a secured method, `method_security` takes the cache attributes off and puts the cache inside its checks. A cache attribute that it cannot recognize is a compile error.

**Only `#[pre_authorize]` combines with `#[cacheable]`.** A cached value is decoded from JSON and so loses `#[serde(skip)]` fields, and a rule that runs on the value could answer differently on a hit. With `#[pre_filter]`, elements that differ only in such a field give the same key. `#[post_authorize]`, `#[post_filter]` and `#[pre_filter]` with `#[cacheable]` are therefore compile errors. This was found during the build and changes the first design. `#[post_authorize]` with `#[cache_evict]` is a compile error too: the change has already run when the rule denies, so both evicting and not evicting would be wrong.

## Consequences

- `moka` and five further third-party crates are new in `Cargo.lock`. No `ring` crate enters the tree. A build without the boot features `cache` and `cache-redis` does not depend on the crate through boot.
- A user cannot cache a filtered or post-checked method directly. The value can be cached in a method of its own and checked in the caller.
- A cached method, secured or not, skips on a hit every check that its body makes: a call to a secured method, a read of `SecurityContext::current()` and a check written by hand. Only the rule in `#[pre_authorize]` on the method itself runs. An evicting method evicts even when a check inside its body denies, so every caller that its own rule admits can evict. A macro cannot detect this, so the documentation states that the full rule belongs on the method.
- Callers that miss at the same time each run the method. There is no single flight.
- A load that started before an eviction can store the old value after it.
- With `memory`, an eviction does not reach other instances.
- `#[cache_put]`, hit and miss metrics, an actuator endpoint, a two-level cache, HTTP response caching and attributes on synchronous methods are not covered.
