# Redis

The crate `oxbloom-redis` gives an application one reconnecting Redis connection, configured by the `redis.*` keys, and a Redis [session store](#sessions-in-redis), so that several instances of an application share their sessions. This is module M5a. The decisions are in [ADR 0102](../adr/0102-redis.md) and the public items are in the [API reference](../API.md#419-oxbloom-redis).

## Adding it

```toml
# Cargo.toml
oxbloom-boot = { version = "0.1", features = ["session-redis"] } # or ["redis"] without the store
oxbloom-redis = "0.1"                                            # for RedisConnection and `redis`
```

```toml
# application.toml
[redis]
url = "redis://app:secret@cache:6379/0"

[security.session]
```

The URL holds the password, so give it as an environment variable such as `APP_REDIS__URL` in production. Percent-encode special characters in the user and the password.

Register the auto-configuration with `auto_configurations(oxbloom_boot::auto_configurations())`, or by itself with `.auto_configuration::<RedisAutoConfiguration>()`. It runs only when the `redis` table exists.

| Key | Default | Meaning |
|---|---|---|
| `redis.url` | required | `redis://` or `rediss://`, with optional user, password and database number. A secret. |
| `redis.ssl-bundle` | none | An [SSL bundle](16-ssl-bundles.md#ssl-bundles) with the trust roots or a client certificate. Needs `rediss://` and the feature `ssl`. |
| `redis.connect-timeout` | `5s` | The limit of one connection attempt, and of the startup check. |
| `redis.command-timeout` | `2s` | The limit of each command, connecting included. |
| `redis.connect-on-startup` | `true` | Connect and `PING` while the application starts. |
| `redis.session.key-prefix` | `oxbloom:session:` | Put before the session id to form the key. |

An unknown key, a bad value or a missing `redis.url` fails the startup and names the key, never the URL. A URL with the `#insecure` fragment is refused.

With `connect-on-startup = true`, a server that does not answer fails the boot with a report that names `redis.url`. The check waits at most `connect-timeout`, and the reply to its `PING` is also limited to `command-timeout`. With `false`, the connection is made on first use.

## Your own commands

The bean is `RedisConnection`. Clones share one multiplexed connection, so take a clone and use it with the commands of the `redis` crate, which `oxbloom_redis` re-exports.

```rust
use std::sync::Arc;
use oxbloom_redis::{RedisConnection, redis};

async fn visits(connection: Arc<RedisConnection>) -> redis::RedisResult<i64> {
    let mut connection = (*connection).clone();
    redis::cmd("INCR").arg("visits").query_async(&mut connection).await
}
```

An application that registers its own `RedisConnection` bean replaces the connection everywhere, also for the store and the health indicator.

## Outages and recovery

Every command on a `RedisConnection` is limited to `command-timeout`, connecting and reconnecting included. A command that does not finish in time fails with a `redis` error for which `is_timeout()` is true. The server may still have run it. A blocking command that waits longer than `command-timeout` therefore always fails.

After a lost connection, the connection reconnects by itself. After the server refused to connect, for example with a wrong password or a database number out of range, the failing command returns the error and Oxbloom replaces the connection, so a later command connects again. No restart is needed once the server accepts the URL. The URL is read once, at startup, so a new password in the configuration does need a restart.

## TLS

A `rediss://` URL trusts the certificate roots of the platform. A bundle with a trust store replaces them: its certificates are then the only trusted ones. A bundle can also hold the client certificate. The bundle is read once, and a later reload is not followed.

```toml
[redis]
url = "rediss://cache.internal:6380"
ssl-bundle = "cache"

[ssl.bundle.pem.cache]
trust = "certs/ca.pem"
```

Two limits come from `redis` 1.8.5:

- Every `rediss://` connection fails when any certificate file of the platform trust store cannot be read, also with `ssl-bundle`, because the platform roots are loaded first. The startup report then says that no connection could be made. Fix the file permissions, or point `SSL_CERT_FILE` at a readable certificate file.
- The platform roots are cached once they have been read, for the whole process. A change of the platform roots needs a restart.

## Sessions in Redis

With the feature `session-redis`, a `redis` table and `security.session.store = "memory"` (the default, which means a server-side store), `RedisAutoConfiguration` registers `RedisSessionStore` as the `dyn SessionStore` bean. The `security.session` table still turns the sessions on, see [Sessions](20-sessions.md#sessions). An application's own `dyn SessionStore` bean wins, and `store = "cookie"` uses no store.

Each session is one key with the values and times as JSON, and Redis expires it. `update`, `rotate` and `delete` are atomic, so a slow request cannot bring a logged-out session back. A value under a key that cannot be read counts as an unknown session and is logged without its content. When Redis cannot be reached, each store call fails after at most `command-timeout`, and the session filter answers 503.

Limits:

- There is no per-user session limit and no `SessionRegistry` with this store. `security.session.max-sessions-per-user` fails the startup.
- `security.session.max-sessions` does not apply. The memory is limited by the `maxmemory` settings of the server. An eviction policy can end sessions early, so use `noeviction`, or give the sessions enough memory, when that matters. With `noeviction`, the default of Redis, a full server refuses writes, so requests that write a session get a 503.

Without boot, build the store by hand:

```rust
let client = RedisClient::build(&RedisSettings::from_config(&config)?, None)?;
let store = RedisSessionStore::new(client.connection(), "app:session:", client.command_timeout());
let backend = SessionBackend::Server(Arc::new(store));
```

## Health

With the feature `actuator`, the [health report](17-actuator.md#actuator) has the component `redis`. It sends `PING` within `command-timeout`. It is `UP`, or `DOWN` with the detail `error` set to `timed out` or `connection failed`. The report never shows the URL or a text of the server.

## Testing

The `oxbloom-test` feature `redis` adds `TestRedis`. It reads the server URL from `OXBLOOM_TEST_REDIS_URL`, gives each test its own key prefix and deletes those keys on `close`. The feature also turns on `session-redis` of `oxbloom-boot`.

```rust
let server = TestRedis::from_env();
ContextRunner::new()
    .config_str(server.config_snippet())
    .auto_configuration::<RedisAutoConfiguration>()
    .run(|view| assert!(view.contains::<RedisConnection>()))
    .await;
server.close().await;
```

In this repository, mark such tests `#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]` and name them `redis_conformance_*`: `make test-db` starts a Redis server next to the databases and runs them.

## Not in this slice

Cluster, Sentinel, publish and subscribe, streams, several named connections and a cache abstraction (M5b).
