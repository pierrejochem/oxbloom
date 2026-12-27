//! The health indicator of the Kafka cluster and the listeners.

use std::sync::Arc;

use async_trait::async_trait;
use oxbloom_messaging::kafka::{KafkaTemplate, ListenerContainer};

use crate::{Health, HealthIndicator, Status};

/// Reports Kafka as the component `kafka`.
///
/// The check is [`KafkaTemplate::check`], which asks the cluster for its metadata within
/// `kafka.connect-timeout`, and, when there is a [`ListenerContainer`],
/// [`ListenerContainer::is_subscribed`]. It reports `Up` when both hold. Otherwise it is `Down`
/// and the detail `error` is one of two fixed texts: `connection failed` when the publisher's
/// check fails, and `listeners not subscribed`. The report never contains a host, a user or a
/// text of the cluster.
///
/// The cluster is asked each time, because the listeners notice a lost cluster only after
/// their session has ended, and a consumer without a partition not at all.
///
/// Available with the cargo feature `kafka`.
///
/// # Examples
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use std::sync::Arc;
/// use oxbloom_actuator::{HealthIndicator, KafkaHealthIndicator, Status};
/// use oxbloom_config::Config;
/// use oxbloom_messaging::kafka::{KafkaSettings, KafkaTemplate, TlsMaterial};
///
/// // Nothing listens on port 1.
/// let config = Config::from_str(
///     "[kafka]\nbootstrap-servers = \"127.0.0.1:1\"\nconnect-timeout = \"100ms\"",
/// )?;
/// let settings = KafkaSettings::from_config(&config)?;
/// let template = Arc::new(KafkaTemplate::new(settings, TlsMaterial::default()));
/// let indicator = KafkaHealthIndicator::new(template, None);
/// assert_eq!(indicator.name(), "kafka");
/// let health = indicator.health().await;
/// assert_eq!(health.status, Status::Down);
/// assert_eq!(health.details["error"], "connection failed");
/// # Ok(())
/// # }
/// ```
pub struct KafkaHealthIndicator {
    template: Arc<KafkaTemplate>,
    listeners: Option<Arc<ListenerContainer>>,
}

impl KafkaHealthIndicator {
    /// Creates the indicator of the publisher `template` and of the listeners, when the
    /// application has them.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    /// use oxbloom_actuator::{HealthIndicator, KafkaHealthIndicator};
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::kafka::{
    ///     KafkaSettings, KafkaTemplate, Listener, ListenerContainer, TlsMaterial,
    /// };
    ///
    /// let config = Config::from_str(
    ///     "[kafka]\nbootstrap-servers = \"localhost:9092\"\ngroup-id = \"shop\"",
    /// )?;
    /// let settings = KafkaSettings::from_config(&config)?;
    /// let listener = Listener::new("Orders::on_order", "orders", |_| async { Ok(()) });
    /// let container =
    ///     ListenerContainer::new(settings.clone(), TlsMaterial::default(), vec![listener])?;
    /// let template = KafkaTemplate::new(settings, TlsMaterial::default());
    /// // Creating it opens no connection.
    /// let indicator = KafkaHealthIndicator::new(Arc::new(template), Some(Arc::new(container)));
    /// assert_eq!(indicator.name(), "kafka");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn new(template: Arc<KafkaTemplate>, listeners: Option<Arc<ListenerContainer>>) -> Self {
        Self {
            template,
            listeners,
        }
    }
}

#[async_trait]
impl HealthIndicator for KafkaHealthIndicator {
    fn name(&self) -> &str {
        "kafka"
    }

    async fn health(&self) -> Health {
        let error = match self.template.check().await {
            Ok(()) if self.listeners.as_ref().is_none_or(|l| l.is_subscribed()) => {
                return Health::new(Status::Up);
            }
            Ok(()) => "listeners not subscribed",
            Err(_) => "connection failed",
        };
        Health::new(Status::Down).detail("error", error)
    }
}
