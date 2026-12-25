//! [`RedisSessionStore`], the session store of `oxbloom-security` on Redis.

use std::fmt;
use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use oxbloom_security::{SessionData, SessionError, SessionStore};
use redis::{RedisResult, Script};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::RedisConnection;

/// The version of the stored form.
const VERSION: u8 = 1;

/// The longest `PX` that is sent. The server refuses an expiry whose time does not fit in an
/// `i64` of milliseconds, and `Duration::MAX` means no limit. This is over 30 000 years.
const MAX_TTL_MS: u64 = 1_000_000_000_000_000;

/// Renames `KEYS[1]` to `KEYS[2]` only when it exists, in one atomic step. `RENAME` keeps the
/// value and the remaining lifetime.
const ROTATE: &str = "if redis.call('EXISTS',KEYS[1])==0 then return 0 end; \
                      redis.call('RENAME',KEYS[1],KEYS[2]); return 1";

/// The stored form of a session. The times are milliseconds since the Unix epoch.
#[derive(Serialize, Deserialize)]
struct Stored {
    v: u8,
    created: u64,
    touched: u64,
    values: Map<String, Value>,
}

/// A time before the epoch is stored as the epoch.
fn millis(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

fn time(millis: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_millis(millis))
}

fn encode(data: &SessionData) -> Result<Vec<u8>, SessionError> {
    let stored = Stored {
        v: VERSION,
        created: millis(data.created()),
        touched: millis(data.touched()),
        values: data.values().clone(),
    };
    serde_json::to_vec(&stored).map_err(|_| SessionError::Serialization)
}

/// `None` for bytes that are not a session of this version.
fn decode(bytes: &[u8]) -> Option<SessionData> {
    let stored: Stored = serde_json::from_slice(bytes).ok()?;
    if stored.v != VERSION {
        return None;
    }
    let (created, touched) = (time(stored.created)?, time(stored.touched)?);
    Some(SessionData::from_parts(stored.values, created, touched))
}

/// The `PX` value of `ttl`, or `None` for a `ttl` under one millisecond.
fn expiry(ttl: Duration) -> Option<u64> {
    let ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
    (ms > 0).then(|| ms.min(MAX_TTL_MS))
}

fn unreadable() -> Option<SessionData> {
    tracing::warn!("a stored session could not be read and counts as unknown");
    None
}

/// Server-side sessions in Redis, shared by all instances of an application.
///
/// Each session is one key, the prefix followed by the session id, with the values and the
/// times as versioned JSON; the times are kept to the millisecond. Redis expires the keys, so
/// [`maintain`](SessionStore::maintain) does nothing. A value that cannot be read, for example
/// one of another program, counts as an unknown session and is logged without its content. A
/// `ttl` under one millisecond deletes the session and writes nothing.
///
/// Each call is limited to the command timeout and fails with [`SessionError::Store`], which
/// carries no Redis text. The store has no per-user view, so
/// `security.session.max-sessions-per-user` does not work with it, and
/// `security.session.max-sessions` does not limit it: the `maxmemory` settings of the server
/// bound the memory, and an eviction policy can end sessions early. `Debug` shows neither the
/// URL nor an id.
///
/// # Examples
///
/// ```no_run
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use std::time::{Duration, SystemTime};
/// use oxbloom_config::Config;
/// use oxbloom_redis::{RedisClient, RedisSessionStore, RedisSettings};
/// use oxbloom_security::{SessionData, SessionStore};
///
/// let config = Config::from_str("[redis]\nurl = \"redis://localhost\"")?;
/// let client = RedisClient::build(&RedisSettings::from_config(&config)?, None)?;
/// let store = RedisSessionStore::new(
///     client.connection(),
///     "oxbloom:session:",
///     client.command_timeout(),
/// );
/// let data = SessionData::new(SystemTime::now());
/// store.save("an-id", &data, Duration::from_secs(60)).await?;
/// assert!(store.load("an-id").await?.is_some());
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct RedisSessionStore {
    connection: RedisConnection,
    key_prefix: String,
    command_timeout: Duration,
    rotate: Script,
}

impl fmt::Debug for RedisSessionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisSessionStore")
            .field("command_timeout", &self.command_timeout)
            .finish_non_exhaustive()
    }
}

impl RedisSessionStore {
    /// A store on `connection` that puts `key_prefix` before each session id and limits each
    /// call to `command_timeout`.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use std::time::Duration;
    /// use oxbloom_config::Config;
    /// use oxbloom_redis::{RedisClient, RedisSessionStore, RedisSettings};
    ///
    /// let config = Config::from_str("[redis]\nurl = \"redis://localhost\"")?;
    /// let client = RedisClient::build(&RedisSettings::from_config(&config)?, None)?;
    /// // Creating the store opens no connection and needs no server.
    /// let store = RedisSessionStore::new(client.connection(), "app:", Duration::from_secs(1));
    /// assert!(!format!("{store:?}").contains("localhost"));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn new(
        connection: RedisConnection,
        key_prefix: impl Into<String>,
        command_timeout: Duration,
    ) -> Self {
        Self {
            connection,
            key_prefix: key_prefix.into(),
            command_timeout,
            rotate: Script::new(ROTATE),
        }
    }

    fn key(&self, id: &str) -> String {
        format!("{}{id}", self.key_prefix)
    }

    /// Runs `call` under the command timeout and drops the Redis error text.
    async fn limited<T>(
        &self,
        call: impl Future<Output = RedisResult<T>>,
    ) -> Result<T, SessionError> {
        match tokio::time::timeout(self.command_timeout, call).await {
            Ok(Ok(value)) => Ok(value),
            _ => Err(SessionError::Store),
        }
    }

    /// `SET key value [XX] PX ttl`; whether the server wrote. A `ttl` under one millisecond
    /// deletes the key instead.
    async fn set(
        &self,
        id: &str,
        data: &SessionData,
        ttl: Duration,
        only_existing: bool,
    ) -> Result<bool, SessionError> {
        let Some(ms) = expiry(ttl) else {
            self.delete(id).await?;
            return Ok(false);
        };
        let mut command = redis::cmd("SET");
        command.arg(self.key(id)).arg(encode(data)?);
        if only_existing {
            command.arg("XX");
        }
        command.arg("PX").arg(ms);
        let mut connection = self.connection.clone();
        let reply: Option<String> = self.limited(command.query_async(&mut connection)).await?;
        Ok(reply.is_some())
    }
}

#[async_trait]
impl SessionStore for RedisSessionStore {
    async fn load(&self, id: &str) -> Result<Option<SessionData>, SessionError> {
        let mut command = redis::cmd("GET");
        command.arg(self.key(id));
        let mut connection = self.connection.clone();
        let call = async {
            match command
                .query_async::<Option<Vec<u8>>>(&mut connection)
                .await
            {
                Ok(bytes) => Ok(bytes.map(|bytes| decode(&bytes))),
                // Another program put a list, a hash or the like under the key.
                Err(e) if e.code() == Some("WRONGTYPE") => Ok(Some(None)),
                Err(e) => Err(e),
            }
        };
        Ok(match self.limited(call).await? {
            None => None,
            Some(data) => data.or_else(unreadable),
        })
    }

    async fn save(&self, id: &str, data: &SessionData, ttl: Duration) -> Result<(), SessionError> {
        self.set(id, data, ttl, false).await.map(drop)
    }

    async fn update(
        &self,
        id: &str,
        data: &SessionData,
        ttl: Duration,
    ) -> Result<bool, SessionError> {
        self.set(id, data, ttl, true).await
    }

    async fn delete(&self, id: &str) -> Result<(), SessionError> {
        let mut command = redis::cmd("DEL");
        command.arg(self.key(id));
        let mut connection = self.connection.clone();
        self.limited(command.exec_async(&mut connection)).await
    }

    async fn rotate(&self, old: &str, new: &str) -> Result<bool, SessionError> {
        let mut script = self.rotate.prepare_invoke();
        script.key(self.key(old)).key(self.key(new));
        let mut connection = self.connection.clone();
        let renamed: i64 = self.limited(script.invoke_async(&mut connection)).await?;
        Ok(renamed == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let created = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        let mut data =
            SessionData::from_parts(Map::new(), created, created + Duration::from_secs(5));
        data.values_mut()
            .insert("user".to_owned(), serde_json::json!("alice"));
        let bytes = encode(&data).unwrap();
        assert_eq!(
            String::from_utf8(bytes.clone()).unwrap(),
            r#"{"v":1,"created":1700000000123,"touched":1700000005123,"values":{"user":"alice"}}"#
        );
        assert_eq!(decode(&bytes), Some(data));
    }

    #[test]
    fn unknown_version_is_none() {
        assert_eq!(
            decode(br#"{"v":2,"created":0,"touched":0,"values":{}}"#),
            None
        );
    }

    #[test]
    fn garbage_is_none() {
        for bytes in [
            &b""[..],
            b"\xff\xfe",
            b"not json",
            br#"{"user":"alice"}"#,
            br#"{"v":1,"created":-1,"touched":0,"values":{}}"#,
            br#"{"v":1,"created":0,"touched":0,"values":[]}"#,
        ] {
            assert_eq!(decode(bytes), None, "{bytes:?}");
        }
    }

    #[test]
    fn short_and_endless_lifetimes() {
        assert_eq!(expiry(Duration::ZERO), None);
        assert_eq!(expiry(Duration::from_micros(999)), None);
        assert_eq!(expiry(Duration::from_millis(1)), Some(1));
        assert_eq!(expiry(Duration::MAX), Some(MAX_TTL_MS));
    }
}
