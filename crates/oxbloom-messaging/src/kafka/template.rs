//! [`KafkaTemplate`], the publisher.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rdkafka::error::{KafkaError as ClientError, RDKafkaErrorCode};
use rdkafka::message::OwnedHeaders;
use rdkafka::producer::{FutureProducer, FutureRecord, Producer};
use serde::Serialize;
use tokio::sync::Mutex;

use super::client::{LogContext, client_config, creation_error};
use super::{KafkaError, KafkaSettings, TlsMaterial, check_settings};

/// The longest `librdkafka` waits for a new topic to appear, its own default.
const MAX_PROPAGATION: Duration = Duration::from_secs(30);

/// The longest `message.timeout.ms` that `librdkafka` takes.
const MAX_MESSAGE_TIMEOUT_MS: u128 = i32::MAX as u128;

/// A producer and what its context has seen.
#[derive(Clone)]
struct Handle {
    producer: FutureProducer<LogContext>,
    /// A broker refused the TLS or SASL handshake, and nothing was confirmed since.
    refused: Arc<AtomicBool>,
}

/// Publishes JSON records and waits until the cluster has confirmed them.
///
/// It has one idempotent producer that waits for all in-sync replicas (`acks=all`), made on
/// the first use and replaced after a fatal error. It creates no topic. Call it inside a Tokio
/// runtime with the time driver. The `Debug` output shows no setting.
///
/// # Examples
///
/// ```no_run
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use oxbloom_config::Config;
/// use oxbloom_messaging::kafka::{KafkaSettings, KafkaTemplate, TlsMaterial};
///
/// let config = Config::from_str("[kafka]\nbootstrap-servers = \"localhost:9092\"")?;
/// let settings = KafkaSettings::from_config(&config)?;
/// let template = KafkaTemplate::new(settings, TlsMaterial::default());
/// template.publish("orders", &["apple", "pear"]).await?;
/// template.close().await;
/// # Ok(())
/// # }
/// ```
pub struct KafkaTemplate {
    settings: KafkaSettings,
    tls: TlsMaterial,
    handle: Mutex<Option<Handle>>,
}

impl KafkaTemplate {
    /// A publisher for the cluster of `settings`. It does not connect yet.
    ///
    /// `tls` is the material of `settings.ssl_bundle`, which the caller resolves.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::kafka::{KafkaSettings, KafkaTemplate, TlsMaterial};
    ///
    /// let config = Config::from_str(
    ///     "[kafka]\nbootstrap-servers = \"a:9092\"\ntls = true\n\
    ///      [kafka.sasl]\nmechanism = \"plain\"\nusername = \"app\"\npassword = \"hunter2\"",
    /// )?;
    /// let settings = KafkaSettings::from_config(&config)?;
    /// let template = KafkaTemplate::new(settings, TlsMaterial::default());
    /// assert!(!format!("{template:?}").contains("hunter2"));
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn new(settings: KafkaSettings, tls: TlsMaterial) -> Self {
        Self {
            settings,
            tls,
            handle: Mutex::new(None),
        }
    }

    /// Publishes `message` as JSON to `topic`, without a key, and returns after the cluster
    /// has confirmed it.
    ///
    /// The whole call is limited by `publish-timeout`. After [`KafkaError::Timeout`], and when
    /// the returned future is dropped, the record may still arrive: publishing it again can
    /// store it twice.
    ///
    /// # Errors
    ///
    /// - [`KafkaError::Serialize`] when `message` cannot be written as JSON.
    /// - [`KafkaError::UnknownTopic`] when there is no such topic. It is noticed within
    ///   `publish-timeout`; with a very short one it can be a `Timeout` instead.
    /// - [`KafkaError::InvalidTopic`] when the cluster refuses the topic name.
    /// - [`KafkaError::TooLarge`] when the client or the cluster does not take the size.
    /// - [`KafkaError::Timeout`] when no confirmation arrives in time, an unreachable cluster
    ///   included.
    /// - [`KafkaError::Connect`] when a broker refuses the TLS or SASL handshake, and when the
    ///   client cannot be built without `tls`.
    /// - [`KafkaError::Tls`] and [`KafkaError::BundleWithoutTls`] as in
    ///   [`check_connection`](super::check_connection).
    /// - [`KafkaError::Publish`] for every other failure.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::kafka::{KafkaError, KafkaTemplate};
    /// # async fn place(template: &KafkaTemplate) -> Result<(), KafkaError> {
    /// template.publish("orders", &("apple", 3)).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn publish<T: Serialize + ?Sized>(
        &self,
        topic: &str,
        message: &T,
    ) -> Result<(), KafkaError> {
        self.publish_json(topic, None, message).await
    }

    /// Publishes `message` with `key`, as [`publish`](Self::publish) does. Records with the
    /// same key go to the same partition, and so stay in order.
    ///
    /// # Errors
    ///
    /// As [`publish`](Self::publish).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::kafka::{KafkaError, KafkaTemplate};
    /// # async fn place(template: &KafkaTemplate) -> Result<(), KafkaError> {
    /// template.publish_with_key("orders", "customer-7", &("apple", 3)).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn publish_with_key<T: Serialize + ?Sized>(
        &self,
        topic: &str,
        key: &str,
        message: &T,
    ) -> Result<(), KafkaError> {
        self.publish_json(topic, Some(key.as_bytes()), message)
            .await
    }

    /// Asks the cluster for its metadata, within `connect-timeout`: whether it is reachable
    /// and accepts the credentials and the TLS configuration. A failing check may take all of
    /// that time.
    ///
    /// # Errors
    ///
    /// [`KafkaError::Connect`], [`KafkaError::Tls`] and [`KafkaError::BundleWithoutTls`] as in
    /// [`check_connection`](super::check_connection).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::kafka::{KafkaError, KafkaTemplate};
    /// # async fn start(template: &KafkaTemplate) -> Result<(), KafkaError> {
    /// template.check().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn check(&self) -> Result<(), KafkaError> {
        let producer = self.handle().await?.producer;
        let timeout = self.settings.connect_timeout;
        // Asking blocks.
        tokio::task::spawn_blocking(move || {
            let answer = producer.client().fetch_metadata(None, timeout);
            answer.map(drop).map_err(|_| KafkaError::Connect)
        })
        .await
        .map_err(|_| KafkaError::Connect)?
    }

    /// Waits for the records that are still on their way, at most `publish-timeout`, and
    /// gives up the producer. A later publish makes a new one.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::kafka::KafkaTemplate;
    /// # async fn stop(template: &KafkaTemplate) {
    /// template.close().await;
    /// # }
    /// ```
    pub async fn close(&self) {
        let Some(handle) = self.handle.lock().await.take() else {
            return;
        };
        let timeout = self.settings.publish_timeout;
        // Flushing and destroying a producer block. A record that is still not confirmed is
        // lost here, and its publish has failed or will fail.
        let _ = tokio::task::spawn_blocking(move || {
            let _ = handle.producer.flush(timeout);
            drop(handle);
        })
        .await;
    }

    /// Publishes the bytes of a record within `publish-timeout`.
    pub(crate) async fn publish_raw(
        &self,
        topic: &str,
        key: Option<&[u8]>,
        payload: Option<&[u8]>,
        headers: OwnedHeaders,
    ) -> Result<(), KafkaError> {
        let timeout = self.settings.publish_timeout;
        let mut refused = None;
        let sent = tokio::time::timeout(timeout, async {
            let handle = self.handle().await?;
            refused = Some(handle.refused.clone());
            let mut record = FutureRecord::<[u8], [u8]>::to(topic).headers(headers);
            record.key = key;
            record.payload = payload;
            // The time is only for a full queue.
            match handle.producer.send(record, timeout).await {
                Ok(_) => {
                    handle.refused.store(false, Ordering::Relaxed);
                    Ok(())
                }
                Err((error, _)) => Err(publish_error(&error)),
            }
        })
        .await
        .unwrap_or(Err(KafkaError::Timeout));
        match sent {
            // A refused handshake shows only as records that never leave.
            Err(KafkaError::Timeout)
                if refused.is_some_and(|flag| flag.load(Ordering::Relaxed)) =>
            {
                Err(KafkaError::Connect)
            }
            sent => sent,
        }
    }

    async fn publish_json<T: Serialize + ?Sized>(
        &self,
        topic: &str,
        key: Option<&[u8]>,
        message: &T,
    ) -> Result<(), KafkaError> {
        let body = serde_json::to_vec(message).map_err(|_| KafkaError::Serialize)?;
        self.publish_raw(topic, key, Some(&body), OwnedHeaders::new())
            .await
    }

    /// The producer, or a new one when there is none or it has met a fatal error.
    async fn handle(&self) -> Result<Handle, KafkaError> {
        let mut current = self.handle.lock().await;
        if let Some(handle) = current.as_ref() {
            if handle.producer.client().fatal_error().is_none() {
                return Ok(handle.clone());
            }
            tracing::warn!("the Kafka producer met a fatal error and is replaced");
        }
        check_settings(&self.settings, &self.tls)?;
        let broken = current.take();
        let mut config = client_config(&self.settings, &self.tls);
        let timeout = self.settings.publish_timeout;
        config
            // Implies `acks=all` and retries that keep the order.
            .set("enable.idempotence", "true")
            .set("allow.auto.create.topics", "false")
            // `librdkafka` gives up on a record when its publish does.
            .set(
                "message.timeout.ms",
                timeout
                    .as_millis()
                    .clamp(1, MAX_MESSAGE_TIMEOUT_MS)
                    .to_string(),
            )
            // Below the publish limit, so that a missing topic is reported as such.
            .set(
                "topic.metadata.propagation.max.ms",
                (timeout / 2).min(MAX_PROPAGATION).as_millis().to_string(),
            );
        let context = LogContext::new(&self.settings);
        let refused = context.refused();
        let encrypted = self.settings.tls;
        // Creating a client reads certificates, and destroying one waits for its thread.
        let producer = tokio::task::spawn_blocking(move || {
            drop(broken);
            config
                .create_with_context(context)
                .map_err(|_| creation_error(encrypted))
        })
        .await
        .map_err(|_| KafkaError::Connect)??;
        let handle = Handle { producer, refused };
        *current = Some(handle.clone());
        Ok(handle)
    }
}

/// The error of a record that the client or the cluster did not take.
fn publish_error(error: &ClientError) -> KafkaError {
    use RDKafkaErrorCode as Code;
    match error.rdkafka_error_code() {
        Some(Code::UnknownTopic | Code::UnknownTopicOrPartition) => KafkaError::UnknownTopic,
        Some(Code::InvalidTopic) => KafkaError::InvalidTopic,
        Some(Code::MessageSizeTooLarge | Code::MessageBatchTooLarge) => KafkaError::TooLarge,
        Some(Code::MessageTimedOut | Code::RequestTimedOut) => KafkaError::Timeout,
        Some(Code::Authentication | Code::SSL) => KafkaError::Connect,
        _ => KafkaError::Publish,
    }
}

impl fmt::Debug for KafkaTemplate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KafkaTemplate").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_errors_become_their_variants() {
        for (code, expected) in [
            (RDKafkaErrorCode::UnknownTopic, KafkaError::UnknownTopic),
            (
                RDKafkaErrorCode::UnknownTopicOrPartition,
                KafkaError::UnknownTopic,
            ),
            (RDKafkaErrorCode::InvalidTopic, KafkaError::InvalidTopic),
            (RDKafkaErrorCode::MessageSizeTooLarge, KafkaError::TooLarge),
            (RDKafkaErrorCode::MessageTimedOut, KafkaError::Timeout),
            (RDKafkaErrorCode::Authentication, KafkaError::Connect),
            (RDKafkaErrorCode::Fatal, KafkaError::Publish),
        ] {
            let error = ClientError::MessageProduction(code);
            assert_eq!(publish_error(&error), expected, "{code:?}");
        }
    }
}
