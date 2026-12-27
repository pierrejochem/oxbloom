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

/// The largest `message.max.bytes` that `librdkafka` takes.
const MAX_MESSAGE_BYTES: &str = "1000000000";

/// A producer and what its context has seen.
#[derive(Clone)]
struct Handle {
    producer: FutureProducer<LogContext>,
    /// A broker refused the TLS or SASL handshake since the last successful check.
    refused: Arc<AtomicBool>,
    /// The cluster has confirmed a record of this producer.
    confirmed: Arc<AtomicBool>,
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
    /// Whether it publishes copies of records that a topic has taken.
    copies: bool,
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
            copies: false,
            handle: Mutex::new(None),
        }
    }

    /// A publisher of dead-letter copies. It leaves the limit of the size to the topic, and
    /// compresses, because the topic of the record may have taken it only compressed.
    pub(crate) fn for_dead_letters(settings: KafkaSettings, tls: TlsMaterial) -> Self {
        Self {
            copies: true,
            ..Self::new(settings, tls)
        }
    }

    /// Publishes `message` as JSON to `topic`, without a key, and returns after the cluster
    /// has confirmed it.
    ///
    /// The whole call is limited by `publish-timeout`. After [`KafkaError::Timeout`] or
    /// [`KafkaError::Connect`], and when the returned future is dropped, the record may still
    /// arrive: publishing it again can store it twice.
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
    /// - [`KafkaError::Connect`] when no confirmation arrives in time, a broker has refused the
    ///   TLS or SASL handshake and the producer has had no confirmation yet; and when the
    ///   client cannot be built without `tls`. Another broker may have taken the record, so it
    ///   may still have arrived.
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
        let Handle {
            producer, refused, ..
        } = self.handle().await?;
        let timeout = self.settings.connect_timeout;
        // Asking blocks.
        tokio::task::spawn_blocking(move || {
            let answer = producer.client().fetch_metadata(None, timeout);
            answer.map(drop).map_err(|_| KafkaError::Connect)
        })
        .await
        .map_err(|_| KafkaError::Connect)??;
        refused.store(false, Ordering::Relaxed);
        Ok(())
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
        let mut used = None;
        let sent = tokio::time::timeout(timeout, async {
            let handle = self.handle().await?;
            used = Some((handle.refused.clone(), handle.confirmed.clone()));
            let mut record = FutureRecord::<[u8], [u8]>::to(topic).headers(headers);
            record.key = key;
            record.payload = payload;
            // The time is only for a full queue.
            match handle.producer.send(record, timeout).await {
                Ok(_) => {
                    handle.confirmed.store(true, Ordering::Relaxed);
                    Ok(())
                }
                Err((error, _)) => Err(publish_error(&error)),
            }
        })
        .await
        .unwrap_or(Err(KafkaError::Timeout));
        match sent {
            // A refused handshake shows only as records that never leave. After a first
            // confirmation records can leave, and only `Timeout` says that they may arrive.
            Err(KafkaError::Timeout)
                if used.is_some_and(|(refused, confirmed)| {
                    refused.load(Ordering::Relaxed) && !confirmed.load(Ordering::Relaxed)
                }) =>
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
            tracing::warn!(
                target: "oxbloom::kafka",
                "the Kafka producer met a fatal error and is replaced"
            );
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
        if self.copies {
            config
                // For the size before the compression.
                .set("message.max.bytes", MAX_MESSAGE_BYTES)
                .set("compression.type", "zstd")
                // The topic limits the size of a batch, not of a record.
                .set("batch.num.messages", "1");
        }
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
        let handle = Handle {
            producer,
            refused,
            confirmed: Arc::default(),
        };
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
    use oxbloom_config::Config;

    use super::*;

    fn template(servers: &str) -> KafkaTemplate {
        let toml = format!("[kafka]\nbootstrap-servers = \"{servers}\"");
        let config = Config::from_str(&toml).unwrap();
        let settings = KafkaSettings::from_config(&config).unwrap();
        KafkaTemplate::new(settings, TlsMaterial::default())
    }

    /// The result of a publish that times out, by a producer that saw a refused handshake.
    async fn timed_out_after_a_refusal(confirmed: bool) -> Result<(), KafkaError> {
        let mut template = template("127.0.0.1:1");
        template.settings.publish_timeout = Duration::from_millis(300);
        let handle = template.handle().await.unwrap();
        handle.refused.store(true, Ordering::Relaxed);
        handle.confirmed.store(confirmed, Ordering::Relaxed);
        template.publish("orders", &1).await
    }

    #[tokio::test]
    async fn a_refusal_is_connect_only_before_the_first_confirmation() {
        let before = timed_out_after_a_refusal(false).await;
        assert_eq!(before, Err(KafkaError::Connect));
        // The record may have been sent, which only `Timeout` says.
        let after = timed_out_after_a_refusal(true).await;
        assert_eq!(after, Err(KafkaError::Timeout));
    }

    #[tokio::test]
    #[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
    async fn kafka_conformance_a_successful_check_forgets_a_refusal() {
        let servers = std::env::var("OXBLOOM_TEST_KAFKA_SERVERS")
            .expect("OXBLOOM_TEST_KAFKA_SERVERS is not set");
        let template = template(&servers);
        let handle = template.handle().await.unwrap();
        handle.refused.store(true, Ordering::Relaxed);
        assert_eq!(template.check().await, Ok(()));
        assert!(!handle.refused.load(Ordering::Relaxed));
    }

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
