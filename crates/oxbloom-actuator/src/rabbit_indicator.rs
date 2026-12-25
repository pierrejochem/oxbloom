//! The health indicator of the RabbitMQ connections.

use std::sync::Arc;

use async_trait::async_trait;
use oxbloom_messaging::amqp::{AmqpError, ListenerContainer, RabbitTemplate};

use crate::{Health, HealthIndicator, Status};

/// Reports the RabbitMQ connections as the component `rabbit`.
///
/// The check is [`RabbitTemplate::check`], which connects when the publisher has no open
/// connection, within `amqp.connect-timeout`, and, when there is a [`ListenerContainer`],
/// [`ListenerContainer::is_subscribed`]. It reports `Up` when both hold. Otherwise it is `Down`
/// and the detail `error` is one of three fixed texts: `timed out` when the broker did not answer
/// in time, `connection failed` for every other failure of the publisher, and `listeners not
/// subscribed`. The report never contains the URL, a host, a user or a text of the broker.
///
/// An open connection of the publisher is not probed: a lost one is noticed by the heartbeat at
/// the latest.
///
/// Available with the cargo feature `amqp`.
///
/// # Examples
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use std::sync::Arc;
/// use oxbloom_actuator::{HealthIndicator, RabbitHealthIndicator, Status};
/// use oxbloom_config::Config;
/// use oxbloom_messaging::amqp::{AmqpSettings, RabbitTemplate, TlsMaterial};
///
/// // Nothing listens on port 1.
/// let config = Config::from_str("[amqp]\nurl = \"amqp://127.0.0.1:1\"")?;
/// let settings = AmqpSettings::from_config(&config)?;
/// let template = Arc::new(RabbitTemplate::new(settings, TlsMaterial::default()));
/// let indicator = RabbitHealthIndicator::new(template, None);
/// assert_eq!(indicator.name(), "rabbit");
/// let health = indicator.health().await;
/// assert_eq!(health.status, Status::Down);
/// assert_eq!(health.details["error"], "connection failed");
/// # Ok(())
/// # }
/// ```
pub struct RabbitHealthIndicator {
    template: Arc<RabbitTemplate>,
    listeners: Option<Arc<ListenerContainer>>,
}

impl RabbitHealthIndicator {
    /// Creates the indicator of the publisher `template` and of the listeners, when the
    /// application has them.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    /// use oxbloom_actuator::{HealthIndicator, RabbitHealthIndicator};
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::amqp::{
    ///     AmqpSettings, Listener, ListenerContainer, RabbitTemplate, TlsMaterial,
    /// };
    ///
    /// let config = Config::from_str("[amqp]\nurl = \"amqp://localhost\"")?;
    /// let settings = AmqpSettings::from_config(&config)?;
    /// let listener = Listener::new("Orders::on_order", "orders", |_| async { Ok(()) });
    /// let container =
    ///     ListenerContainer::new(settings.clone(), TlsMaterial::default(), vec![listener])?;
    /// let template = RabbitTemplate::new(settings, TlsMaterial::default());
    /// // Creating it opens no connection.
    /// let indicator = RabbitHealthIndicator::new(Arc::new(template), Some(Arc::new(container)));
    /// assert_eq!(indicator.name(), "rabbit");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn new(template: Arc<RabbitTemplate>, listeners: Option<Arc<ListenerContainer>>) -> Self {
        Self {
            template,
            listeners,
        }
    }
}

#[async_trait]
impl HealthIndicator for RabbitHealthIndicator {
    fn name(&self) -> &str {
        "rabbit"
    }

    async fn health(&self) -> Health {
        let error = match self.template.check().await {
            Ok(()) if self.listeners.as_ref().is_none_or(|l| l.is_subscribed()) => {
                return Health::new(Status::Up);
            }
            Ok(()) => "listeners not subscribed",
            Err(AmqpError::Timeout) => "timed out",
            Err(_) => "connection failed",
        };
        Health::new(Status::Down).detail("error", error)
    }
}
