//! [`RabbitTemplate`], the publisher.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use lapin::options::{BasicPublishOptions, ConfirmSelectOptions};
use lapin::types::{AMQPValue, FieldTable, ShortString};
use lapin::{BasicProperties, Channel, Confirmation, Connection};
use serde::Serialize;
use tokio::sync::Semaphore;

use super::connection::connect;
use super::{AmqpError, AmqpSettings, TlsMaterial};
use crate::jobs::retry::ATTEMPT_HEADER;

/// How many publishes can wait for their confirmation at once.
const CHANNELS: usize = 8;

/// The AMQP delivery mode of a persistent message.
const PERSISTENT: u8 = 2;

/// Publishes JSON messages and waits until the broker has taken them.
///
/// It has one connection, made on the first use and replaced when lost, and up to 8 channels,
/// so up to 8 publishes wait for their confirmation at once; more of them wait for a channel.
/// Call it inside a Tokio runtime with the time and IO drivers. It neither retries nor buffers.
/// The `Debug` output does not contain the URL.
///
/// # Examples
///
/// ```no_run
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use oxbloom_config::Config;
/// use oxbloom_messaging::amqp::{AmqpSettings, RabbitTemplate, TlsMaterial};
///
/// let config = Config::from_str("[amqp]\nurl = \"amqp://localhost\"")?;
/// let settings = AmqpSettings::from_config(&config)?;
/// let template = RabbitTemplate::new(settings, TlsMaterial::default());
/// template.publish("orders", &["apple", "pear"]).await?;
/// template.close().await;
/// # Ok(())
/// # }
/// ```
pub struct RabbitTemplate {
    settings: AmqpSettings,
    tls: TlsMaterial,
    connection: tokio::sync::Mutex<Option<Arc<Connection>>>,
    /// One permit per channel in use.
    permits: Semaphore,
    /// The channels in confirm mode that have no unconfirmed publish.
    idle: Mutex<Vec<Channel>>,
}

impl RabbitTemplate {
    /// A publisher for the broker of `settings`. It does not connect yet.
    ///
    /// `tls` is the material of `settings.ssl_bundle`, which the caller resolves.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::amqp::{AmqpSettings, RabbitTemplate, TlsMaterial};
    ///
    /// let config = Config::from_str("[amqp]\nurl = \"amqp://app:hunter2@broker\"")?;
    /// let settings = AmqpSettings::from_config(&config)?;
    /// let template = RabbitTemplate::new(settings, TlsMaterial::default());
    /// assert!(!format!("{template:?}").contains("hunter2"));
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn new(settings: AmqpSettings, tls: TlsMaterial) -> Self {
        Self {
            settings,
            tls,
            connection: tokio::sync::Mutex::new(None),
            permits: Semaphore::new(CHANNELS),
            idle: Mutex::default(),
        }
    }

    /// Publishes `message` as persistent JSON to the queue named `queue`, through the default
    /// exchange, and returns after the broker has confirmed it.
    ///
    /// The whole call, a connection attempt included, is limited by `publish-timeout`. After
    /// [`AmqpError::Timeout`], and when the returned future is dropped, the message may still
    /// have arrived: publishing it again can deliver it twice.
    ///
    /// A connection attempt that needs longer than `publish-timeout` is abandoned with the
    /// publish. When `publish-timeout` is below the real connect time, publishes alone never
    /// connect; [`check`](Self::check), limited by `connect-timeout`, can.
    ///
    /// # Errors
    ///
    /// - [`AmqpError::Serialize`] when `message` cannot be written as JSON.
    /// - [`AmqpError::Unroutable`] when there is no such queue.
    /// - [`AmqpError::Rejected`] when the broker refuses the message, as a full queue does.
    /// - [`AmqpError::Timeout`] when the broker does not answer in time.
    /// - [`AmqpError::Publish`] when the channel or connection fails, and for a queue name
    ///   longer than 255 bytes.
    /// - The errors of [`check_connection`](super::check_connection) when it cannot connect.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::amqp::{AmqpError, RabbitTemplate};
    /// # async fn place(template: &RabbitTemplate) -> Result<(), AmqpError> {
    /// template.publish("orders", &("apple", 3)).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn publish<T: Serialize + ?Sized>(
        &self,
        queue: &str,
        message: &T,
    ) -> Result<(), AmqpError> {
        self.publish_to("", queue, message).await
    }

    /// Publishes `message` to `exchange` with `routing_key`, as [`publish`](Self::publish)
    /// does.
    ///
    /// # Errors
    ///
    /// As [`publish`](Self::publish): [`AmqpError::Unroutable`] when no queue is bound for the
    /// routing key, and [`AmqpError::Publish`] when there is no such exchange, or when the
    /// exchange name or the routing key is longer than 255 bytes.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::amqp::{AmqpError, RabbitTemplate};
    /// # async fn announce(template: &RabbitTemplate) -> Result<(), AmqpError> {
    /// template.publish_to("events", "order.placed", &42).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn publish_to<T: Serialize + ?Sized>(
        &self,
        exchange: &str,
        routing_key: &str,
        message: &T,
    ) -> Result<(), AmqpError> {
        // AMQP names hold at most 255 bytes; `lapin`'s `From<&str>` panics on a longer one.
        let exchange = ShortString::try_new(exchange).map_err(|_| AmqpError::Publish)?;
        let routing_key = ShortString::try_new(routing_key).map_err(|_| AmqpError::Publish)?;
        let body = serde_json::to_vec(message).map_err(|_| AmqpError::Serialize)?;
        self.send_in_time(exchange, routing_key, &body, BasicProperties::default())
            .await
    }

    /// Publishes `body`, the JSON of a job, to `queue` for the run number `attempt`, with the
    /// guarantees and the time limit of [`publish`](Self::publish).
    ///
    /// Its only header is the attempt. With the headers that the broker adds to a dead-lettered
    /// message, it would drop a job that fails often as a cycle.
    pub(crate) async fn publish_retry(
        &self,
        queue: &str,
        body: &[u8],
        attempt: u32,
    ) -> Result<(), AmqpError> {
        let queue = ShortString::try_new(queue).map_err(|_| AmqpError::Publish)?;
        let mut headers = FieldTable::default();
        headers.insert(
            ATTEMPT_HEADER.into(),
            AMQPValue::LongLongInt(attempt.into()),
        );
        let properties = BasicProperties::default().with_headers(headers);
        self.send_in_time(ShortString::default(), queue, body, properties)
            .await
    }

    /// Connects when there is no open connection, within `connect-timeout`.
    ///
    /// An open connection is not probed: a lost one is noticed by the heartbeat at the latest.
    ///
    /// # Errors
    ///
    /// [`AmqpError::Timeout`], and the errors of
    /// [`check_connection`](super::check_connection).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::amqp::{AmqpError, RabbitTemplate};
    /// # async fn start(template: &RabbitTemplate) -> Result<(), AmqpError> {
    /// template.check().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn check(&self) -> Result<(), AmqpError> {
        tokio::time::timeout(self.settings.connect_timeout, self.connection())
            .await
            .map_err(|_| AmqpError::Timeout)?
            .map(|_| ())
    }

    /// Closes the channels and the connection, within `connect-timeout`. A publish that still
    /// waits for its confirmation then fails, and a later publish connects again.
    ///
    /// When publishes keep the connection busy connecting for longer than `connect-timeout`,
    /// it returns without closing: a connection made after that stays open until the next
    /// `close` or until the template is dropped.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::amqp::RabbitTemplate;
    /// # async fn stop(template: &RabbitTemplate) {
    /// template.close().await;
    /// # }
    /// ```
    pub async fn close(&self) {
        // A failed close leaves nothing to do, and neither does one cut off after the
        // connection was taken: dropping it closes it. Cut off while still waiting for the
        // lock, which a connecting publish holds, the connection is not closed here.
        let _ = tokio::time::timeout(self.settings.connect_timeout, async {
            let connection = self.connection.lock().await.take();
            self.idle().clear();
            if let Some(connection) = connection {
                let _ = connection.close(200, "OK".into()).await;
            }
        })
        .await;
    }

    /// [`send`](Self::send) within `publish-timeout`.
    async fn send_in_time(
        &self,
        exchange: ShortString,
        routing_key: ShortString,
        body: &[u8],
        properties: BasicProperties,
    ) -> Result<(), AmqpError> {
        tokio::time::timeout(
            self.settings.publish_timeout,
            self.send(exchange, routing_key, body, properties),
        )
        .await
        .map_err(|_| AmqpError::Timeout)?
    }

    /// One publish of persistent JSON on a channel of its own. The channel returns to the idle
    /// ones only after a confirmation; on an error, or when this future is dropped, it is
    /// dropped and so closed. A returned message therefore never reaches a later publish.
    async fn send(
        &self,
        exchange: ShortString,
        routing_key: ShortString,
        body: &[u8],
        properties: BasicProperties,
    ) -> Result<(), AmqpError> {
        // The semaphore is never closed.
        let _permit = self
            .permits
            .acquire()
            .await
            .map_err(|_| AmqpError::Publish)?;
        let channel = self.channel().await?;
        let options = BasicPublishOptions {
            mandatory: true,
            ..BasicPublishOptions::default()
        };
        let properties = properties
            .with_delivery_mode(PERSISTENT)
            .with_content_type("application/json".into());
        let confirmation = channel
            .basic_publish(exchange, routing_key, options, body, properties)
            .await
            .map_err(|_| AmqpError::Publish)?
            .await
            .map_err(|_| AmqpError::Publish)?;
        let result = match confirmation {
            Confirmation::Ack(None) => Ok(()),
            Confirmation::Ack(Some(_)) => Err(AmqpError::Unroutable),
            Confirmation::Nack(_) => Err(AmqpError::Rejected),
            // Not in confirm mode, which `channel` rules out: not a success.
            Confirmation::NotRequested => return Err(AmqpError::Publish),
        };
        self.idle().push(channel);
        result
    }

    /// An idle channel that is still open, or a new one in confirm mode.
    async fn channel(&self) -> Result<Channel, AmqpError> {
        loop {
            let idle = self.idle().pop();
            match idle {
                Some(channel) if channel.status().connected() => return Ok(channel),
                Some(_) => {}
                None => break,
            }
        }
        let channel = self
            .connection()
            .await?
            .create_channel()
            .await
            .map_err(|_| AmqpError::Publish)?;
        channel
            .confirm_select(ConfirmSelectOptions::default())
            .await
            .map_err(|_| AmqpError::Publish)?;
        Ok(channel)
    }

    /// The open connection, or a new one. One caller connects at a time.
    async fn connection(&self) -> Result<Arc<Connection>, AmqpError> {
        let mut current = self.connection.lock().await;
        if let Some(connection) = current.as_ref()
            && connection.status().connected()
        {
            return Ok(connection.clone());
        }
        // The channels of a lost connection are of no use.
        self.idle().clear();
        let connection = Arc::new(connect(&self.settings, &self.tls).await?);
        *current = Some(connection.clone());
        Ok(connection)
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, Vec<Channel>> {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for RabbitTemplate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RabbitTemplate").finish_non_exhaustive()
    }
}
