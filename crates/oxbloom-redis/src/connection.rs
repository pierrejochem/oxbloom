//! [`RedisConnection`], the connection that bounds each command and recovers from a refused
//! connect.
//!
//! The `ConnectionManager` of `redis` 1.8 keeps the result of a connect and replaces it only
//! after an IO error. A connect that the server refused, for example with `WRONGPASS` or a
//! refused `SELECT`, would be returned to every later command, so the manager is replaced here.

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use redis::aio::{ConnectionLike, ConnectionManager, ConnectionManagerConfig};
use redis::{Client, Cmd, Pipeline, RedisFuture, RedisResult, Value};

use crate::RedisError;

struct Shared {
    client: Client,
    config: ConnectionManagerConfig,
    command_timeout: Duration,
    /// The manager in use and its number, which tells whether it was already replaced.
    current: RwLock<(u64, ConnectionManager)>,
}

/// The Redis connection, for [`redis`] commands. Clones share one multiplexed connection that
/// reconnects by itself, also after the server refused to authenticate and then recovers.
///
/// Every command, connecting included, is limited to `command-timeout`. It fails with a
/// `redis` error for which `is_timeout` is true. The `Debug` output shows no URL.
///
/// # Examples
///
/// ```no_run
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use oxbloom_config::Config;
/// use oxbloom_redis::{RedisClient, RedisConnection, RedisSettings, redis};
///
/// let config = Config::from_str("[redis]\nurl = \"redis://localhost\"")?;
/// let client = RedisClient::build(&RedisSettings::from_config(&config)?, None)?;
/// let mut connection: RedisConnection = client.connection();
/// let visits: i64 = redis::cmd("INCR").arg("visits").query_async(&mut connection).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct RedisConnection {
    shared: Arc<Shared>,
}

impl fmt::Debug for RedisConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisConnection")
            .field("command_timeout", &self.shared.command_timeout)
            .finish_non_exhaustive()
    }
}

impl RedisConnection {
    /// A connection that connects on first use. Call it inside a Tokio runtime.
    pub(crate) fn new(
        client: Client,
        config: ConnectionManagerConfig,
        command_timeout: Duration,
    ) -> RedisResult<Self> {
        let manager = ConnectionManager::new_lazy_with_config(client.clone(), config.clone())?;
        Ok(Self {
            shared: Arc::new(Shared {
                client,
                config,
                command_timeout,
                current: RwLock::new((0, manager)),
            }),
        })
    }

    /// The `command-timeout` that limits each command.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use std::time::Duration;
    /// use oxbloom_config::Config;
    /// use oxbloom_redis::{RedisClient, RedisSettings};
    ///
    /// let config = Config::from_str("[redis]\nurl = \"redis://localhost\"")?;
    /// let client = RedisClient::build(&RedisSettings::from_config(&config)?, None)?;
    /// assert_eq!(client.connection().command_timeout(), Duration::from_secs(2));
    /// # Ok(())
    /// # }
    /// ```
    pub fn command_timeout(&self) -> Duration {
        self.shared.command_timeout
    }

    fn current(&self) -> (u64, ConnectionManager) {
        let current = self.shared.current.read();
        current.unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Replaces the manager `number`, unless another call did that already.
    fn replace(&self, number: u64) {
        let current = self.shared.current.write();
        let mut current = current.unwrap_or_else(PoisonError::into_inner);
        if current.0 != number {
            return;
        }
        let client = self.shared.client.clone();
        let config = self.shared.config.clone();
        if let Ok(manager) = ConnectionManager::new_lazy_with_config(client, config) {
            *current = (number + 1, manager);
        }
    }

    /// After a failed call: replaces the manager when its connect was refused. A kept refusal
    /// answers `PING` with an error too, and a working connection does not. `NOPERM` is a
    /// reply of a working connection whose user may not send `PING`.
    async fn check(&self, error: &redis::RedisError, number: u64, mut manager: ConnectionManager) {
        // The manager replaces itself after an IO error.
        if error.is_io_error() {
            return;
        }
        if let Err(e) = redis::cmd("PING").query_async::<()>(&mut manager).await
            && !e.is_io_error()
            && e.code() != Some("NOPERM")
        {
            self.replace(number);
        }
    }

    /// Sends `PING` and waits at most `limit` in all, connecting included. A connect attempt is
    /// also limited to `redis.connect-timeout` and the reply to `redis.command-timeout`, so a
    /// longer `limit` leaves more time to connect and none for a slower answer.
    ///
    /// # Errors
    ///
    /// [`RedisError::TimedOut`] when there is no answer in time, and
    /// [`RedisError::Unreachable`] for every other failure.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use oxbloom_config::Config;
    /// use oxbloom_redis::{RedisClient, RedisError, RedisSettings};
    ///
    /// // Nothing listens on port 1.
    /// let config = Config::from_str("[redis]\nurl = \"redis://127.0.0.1:1\"")?;
    /// let settings = RedisSettings::from_config(&config)?;
    /// let connection = RedisClient::build(&settings, None)?.connection();
    /// let result = connection.ping(settings.connect_timeout).await;
    /// assert_eq!(result, Err(RedisError::Unreachable));
    /// # Ok(())
    /// # }
    /// ```
    pub async fn ping(&self, limit: Duration) -> Result<(), RedisError> {
        match tokio::time::timeout(limit, self.send_ping()).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) if e.is_timeout() => Err(RedisError::TimedOut),
            Ok(Err(_)) => Err(RedisError::Unreachable),
            Err(_) => Err(RedisError::TimedOut),
        }
    }

    async fn send_ping(&self) -> RedisResult<()> {
        let (number, mut manager) = self.current();
        let result = redis::cmd("PING").query_async::<()>(&mut manager).await;
        if let Err(e) = &result {
            self.check(e, number, manager).await;
        }
        result
    }
}

async fn limited<T>(limit: Duration, call: impl Future<Output = RedisResult<T>>) -> RedisResult<T> {
    tokio::time::timeout(limit, call)
        .await
        .unwrap_or_else(|_| Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into()))
}

impl ConnectionLike for RedisConnection {
    fn req_packed_command<'a>(&'a mut self, cmd: &'a Cmd) -> RedisFuture<'a, Value> {
        Box::pin(limited(self.command_timeout(), async move {
            let (number, mut manager) = self.current();
            let result = manager.send_packed_command(cmd).await;
            if let Err(e) = &result {
                self.check(e, number, manager).await;
            }
            result
        }))
    }

    fn req_packed_commands<'a>(
        &'a mut self,
        pipeline: &'a Pipeline,
        offset: usize,
        count: usize,
    ) -> RedisFuture<'a, Vec<Value>> {
        Box::pin(limited(self.command_timeout(), async move {
            let (number, mut manager) = self.current();
            let result = manager.send_packed_commands(pipeline, offset, count).await;
            if let Err(e) = &result {
                self.check(e, number, manager).await;
            }
            result
        }))
    }

    fn get_db(&self) -> i64 {
        self.shared
            .client
            .get_connection_info()
            .redis_settings()
            .db()
    }
}
