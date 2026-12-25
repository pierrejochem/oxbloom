//! The health indicator of the Redis connection.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use oxbloom_redis::{RedisConnection, RedisError};

use crate::{Health, HealthIndicator, Status};

/// Reports the Redis connection as the component `redis`.
///
/// The check sends `PING` within its timeout, connecting included. When the server answers, the
/// status is `Up`. Otherwise it is `Down` and the detail `error` is one of two fixed texts:
/// `timed out` when there was no answer in time, and `connection failed` for every other failure.
/// The report never contains the URL, a host, a user or a text of the server.
///
/// Available with the cargo feature `redis`.
///
/// # Examples
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use std::sync::Arc;
/// use oxbloom_actuator::{HealthIndicator, RedisHealthIndicator, Status};
/// use oxbloom_config::Config;
/// use oxbloom_redis::{RedisClient, RedisSettings};
///
/// // Nothing listens on port 1.
/// let config = Config::from_str("[redis]\nurl = \"redis://127.0.0.1:1\"")?;
/// let settings = RedisSettings::from_config(&config)?;
/// let client = RedisClient::build(&settings, None)?;
/// let indicator =
///     RedisHealthIndicator::new(Arc::new(client.connection()), settings.command_timeout);
/// assert_eq!(indicator.name(), "redis");
/// let health = indicator.health().await;
/// assert_eq!(health.status, Status::Down);
/// assert_eq!(health.details["error"], "connection failed");
/// # Ok(())
/// # }
/// ```
pub struct RedisHealthIndicator {
    connection: Arc<RedisConnection>,
    timeout: Duration,
}

impl RedisHealthIndicator {
    /// Creates the indicator of `connection`, whose check takes at most `timeout`.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use std::sync::Arc;
    /// use std::time::Duration;
    /// use oxbloom_actuator::{HealthIndicator, RedisHealthIndicator};
    /// use oxbloom_config::Config;
    /// use oxbloom_redis::{RedisClient, RedisSettings};
    ///
    /// let config = Config::from_str("[redis]\nurl = \"redis://localhost\"")?;
    /// let client = RedisClient::build(&RedisSettings::from_config(&config)?, None)?;
    /// // Creating it opens no connection.
    /// let indicator =
    ///     RedisHealthIndicator::new(Arc::new(client.connection()), Duration::from_secs(1));
    /// assert_eq!(indicator.name(), "redis");
    /// # Ok(())
    /// # }
    /// ```
    pub fn new(connection: Arc<RedisConnection>, timeout: Duration) -> Self {
        Self {
            connection,
            timeout,
        }
    }
}

#[async_trait]
impl HealthIndicator for RedisHealthIndicator {
    fn name(&self) -> &str {
        "redis"
    }

    async fn health(&self) -> Health {
        match self.connection.ping(self.timeout).await {
            Ok(()) => Health::new(Status::Up),
            Err(RedisError::TimedOut) => Health::new(Status::Down).detail("error", "timed out"),
            Err(_) => Health::new(Status::Down).detail("error", "connection failed"),
        }
    }
}
