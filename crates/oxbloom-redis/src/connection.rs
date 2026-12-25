//! [`RedisConnection`], the connection that bounds each command and recovers from a refused
//! connect and from a silent server.
//!
//! The `ConnectionManager` of `redis` 1.8 keeps the result of a connect and replaces it only
//! after an IO error. A connect that the server refused, for example with `WRONGPASS` or a
//! refused `SELECT`, would be returned to every later command, so the manager is replaced here.
//!
//! The manager also keeps a connection whose commands time out, for example after a failover or
//! a dropped NAT entry, until the kernel gives the connection up. So the manager is replaced
//! too once its commands have timed out for longer than both timeouts without an answer.

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use redis::aio::{ConnectionLike, ConnectionManager, ConnectionManagerConfig};
use redis::{Client, Cmd, Pipeline, RedisFuture, RedisResult, Value};

use crate::RedisError;

struct Shared {
    client: Client,
    config: ConnectionManagerConfig,
    command_timeout: Duration,
    /// The longer of the connect timeout and the command timeout. A manager without an answer
    /// for longer than this is replaced, so a connect attempt always gets its full time.
    silence_limit: Duration,
    current: RwLock<Current>,
}

/// The manager in use.
struct Current {
    /// Tells whether the manager was already replaced.
    number: u64,
    manager: ConnectionManager,
    /// The first and the last timeout since the last answer.
    timeouts: Option<(Instant, Instant)>,
}

impl Shared {
    fn read(&self) -> RwLockReadGuard<'_, Current> {
        self.current.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Current> {
        self.current.write().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A call that waits for its answer on the manager `number`. Dropping it records a timeout, so
/// a call that an outer time limit drops counts too.
///
/// It only records: a new manager needs the Tokio runtime, which a drop may not have. The next
/// call replaces the manager.
struct Waiting<'a> {
    shared: &'a Shared,
    number: u64,
    answered: bool,
}

impl Waiting<'_> {
    /// The call ended, with an answer or with an error after which the manager reconnects.
    fn answered(mut self) {
        self.answered = true;
        // Most calls find nothing to clear and need no write lock.
        if self.shared.read().timeouts.is_some() {
            let mut current = self.shared.write();
            if current.number == self.number {
                current.timeouts = None;
            }
        }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if self.answered {
            return;
        }
        let mut current = self.shared.write();
        if current.number == self.number {
            let now = Instant::now();
            let first = current.timeouts.map_or(now, |(first, _)| first);
            current.timeouts = Some((first, now));
        }
    }
}

/// The Redis connection, for [`redis`] commands. Clones share one multiplexed connection that
/// reconnects by itself, also after the server refused to authenticate and then recovers.
/// When commands time out for longer than `connect-timeout` and `command-timeout` without an
/// answer in between, the next command uses a new connection.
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
        let connect_timeout = config.connection_timeout().unwrap_or_default();
        Ok(Self {
            shared: Arc::new(Shared {
                client,
                config,
                command_timeout,
                silence_limit: connect_timeout.max(command_timeout),
                current: RwLock::new(Current {
                    number: 0,
                    manager,
                    timeouts: None,
                }),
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

    /// The manager for one call. Replaces a silent one first.
    fn start(&self) -> (ConnectionManager, Waiting<'_>) {
        let silent = {
            let current = self.shared.read();
            current
                .timeouts
                .filter(|(first, last)| last.duration_since(*first) > self.shared.silence_limit)
                .map(|_| current.number)
        };
        if let Some(number) = silent {
            self.replace(number);
        }
        let current = self.shared.read();
        let waiting = Waiting {
            shared: &self.shared,
            number: current.number,
            answered: false,
        };
        (current.manager.clone(), waiting)
    }

    /// Ends a call: records whether it was answered, and checks the manager after an error.
    async fn finish(
        &self,
        error: Option<&redis::RedisError>,
        manager: ConnectionManager,
        waiting: Waiting<'_>,
    ) {
        let number = waiting.number;
        match error {
            Some(e) if e.is_timeout() => drop(waiting),
            _ => waiting.answered(),
        }
        if let Some(e) = error {
            self.check(e, number, manager).await;
        }
    }

    /// Replaces the manager `number`, unless another call did that already.
    fn replace(&self, number: u64) {
        let mut current = self.shared.write();
        if current.number != number {
            return;
        }
        let client = self.shared.client.clone();
        let config = self.shared.config.clone();
        if let Ok(manager) = ConnectionManager::new_lazy_with_config(client, config) {
            *current = Current {
                number: number + 1,
                manager,
                timeouts: None,
            };
        }
    }

    /// After a failed call: replaces the manager when its connect was refused. A kept refusal
    /// answers `PING` with an error too, and a working connection does not, with two
    /// exceptions: `NOPERM` when the user may not send `PING`, and `MISCONF` when the server
    /// cannot persist its data. A refused connect has neither code.
    async fn check(&self, error: &redis::RedisError, number: u64, mut manager: ConnectionManager) {
        // The manager reconnects by itself after an IO error, and `start` handles timeouts.
        if error.is_io_error() {
            return;
        }
        if let Err(e) = redis::cmd("PING").query_async::<()>(&mut manager).await
            && !e.is_io_error()
            && !matches!(e.code(), Some("NOPERM" | "MISCONF"))
        {
            self.replace(number);
        }
    }

    /// Sends `PING` and waits at most `limit` in all, connecting included. A connect attempt is
    /// also limited to `redis.connect-timeout` and the reply to `redis.command-timeout`, so a
    /// longer `limit` leaves more time to connect and none for a slower answer. A server that
    /// answers `NOPERM`, because the user may not send `PING`, is reachable.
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
        let (mut manager, waiting) = self.start();
        let result = redis::cmd("PING").query_async::<()>(&mut manager).await;
        self.finish(result.as_ref().err(), manager, waiting).await;
        match result {
            Err(e) if e.code() == Some("NOPERM") => Ok(()),
            result => result,
        }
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
            let (mut manager, waiting) = self.start();
            let result = manager.send_packed_command(cmd).await;
            self.finish(result.as_ref().err(), manager, waiting).await;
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
            let (mut manager, waiting) = self.start();
            let result = manager.send_packed_commands(pipeline, offset, count).await;
            self.finish(result.as_ref().err(), manager, waiting).await;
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
