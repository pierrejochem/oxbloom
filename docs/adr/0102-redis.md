# ADR 0102: Redis is `oxbloom-redis` on the `redis` crate, with a connection of its own that bounds each command and recovers, and a session store behind a feature

- **Status:** Accepted
- **Date:** 2026-12-24
- **Source:** the Redis design spec `2026-12-24-redis-design.md` (a local file, not linked), its plan `2026-12-24-redis.md` and the implementation of that plan

## Context

Before M5a the sessions of an Oxbloom application lived in one process, or in the cookie. An application that runs as several instances needed a shared store, and the session guide only sketched one. A store is easy to get wrong: a slow request must not bring a logged-out session back, and an outage of the server must not hang requests. The Redis URL holds a password, so it must not reach a log, an error or a health report.

## Decision

**A crate of its own.** `oxbloom-redis` mirrors `oxbloom-data`: settings read leniently from `Config`, a client that connects on first use, and errors with fixed text. The cargo feature `session` adds `RedisSessionStore`, so a build without it does not depend on `oxbloom-security`. The feature `ssl` adds the material of an SSL bundle. Boot has the features `redis` and `session-redis`. A build without them pays nothing.

**The `redis` crate, version 1.8.** It runs on Tokio, takes TLS material as PEM, and its `ConnectionManager` reconnects by itself. `fred` was rejected: it has a larger API that applications would be bound to, for features this slice does not use. An own protocol client was rejected: much work and risk for no benefit. TLS uses rustls with `aws-lc-rs`, never `ring`. The crate re-exports `redis`, and Oxbloom has no command API of its own.

**An own connection type.** The `ConnectionManager` of `redis` 1.8.5 replaces its connect result only after an I/O error. A connect that the server refused, for example with `WRONGPASS` or a refused `SELECT`, would be returned to every later command until a restart. Oxbloom therefore hands out `RedisConnection`, not the manager. It implements `redis::aio::ConnectionLike`, so the command traits of `redis` work on it. After a failed command that is not an I/O error it sends `PING`, and replaces the manager when the `PING` is refused too, except with `NOPERM` or `MISCONF`, which only a working connection answers. The manager also keeps a connection that goes silent, because a response timeout does not make it reconnect. Oxbloom therefore remembers the first timeout since the last answer, and replaces the manager once timeouts have lasted longer than the connect timeout and the command timeout. A call that an outer limit drops counts as a timeout. It also limits each command to `command-timeout`, connecting included, because the manager's response timeout does not cover the wait for a reconnect.

**The session store.** One key per session, the prefix followed by the id, holding versioned JSON. `save` is `SET .. PX`, `update` is `SET .. XX PX`, `rotate` is a Lua script that renames only an existing key, and `delete` is `DEL`. Each is one atomic step, so a deleted session cannot return. Redis expires the keys. A value that cannot be decoded counts as an unknown session.

**No per-user index.** The store does not implement `PrincipalSessions`, so `security.session.max-sessions-per-user` and `SessionRegistry` fail the startup with it. This was decided by the user for M5a: an index that stays correct across expiry and instances is a design of its own.

## Rulings

- An application's own `RedisConnection` bean replaces the connection for the startup check, the health indicator and the store. `redis.url` stays required.
- An application's own `dyn SessionStore` bean wins over the Redis store. With `security.session.store = "cookie"` no store is registered.
- A URL with the insecure TLS fragment of `redis` is refused, and so is a trust store without a certificate, which `redis` would accept and then trust no server.
- With a trust store in the bundle, its certificates replace the platform roots.
- The number of reconnect retries is 1 and is not configurable.
- The `oxbloom-test` feature `redis` turns on `oxbloom-boot/session-redis`, so tests of two instances that share a session need no second feature.

## Consequences

- Nine external crates are new in `Cargo.lock`: `arcstr`, `async-lock`, `backon`, `event-listener-strategy`, `redis`, `ryu`, `sha1_smol`, `tokio-util` and `xxhash-rust`.
- Code that demands the concrete `redis::aio::ConnectionManager` type cannot take the bean.
- With `redis` 1.8.5, every `rediss://` connection fails when any certificate file of the platform cannot be read, with an SSL bundle too, because the platform roots are loaded before the bundle replaces them. A successful load is cached for the process, so a change of the platform roots needs a restart.
- The memory of the sessions is bounded by the server, not by `security.session.max-sessions`. A `maxmemory` eviction policy can end sessions early.
- Cluster, Sentinel, publish and subscribe, streams and several named connections are not covered. The cache abstraction is M5b.
