//! The names of topics and dead-letter topics, their lookup and their creation.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use rdkafka::ClientConfig;
use rdkafka::admin::{
    AdminClient, AdminOptions, ConfigResource, NewTopic, ResourceSpecifier, TopicReplication,
};
use rdkafka::consumer::{BaseConsumer, Consumer};
use rdkafka::error::{KafkaError as ClientError, RDKafkaErrorCode};
use rdkafka::types::RDKafkaRespErr;
use tokio::runtime::Handle;

use super::client::{LogContext, client_config, creation_error, serve_log};
use super::container::TARGET;
use super::{KafkaError, KafkaSettings, TlsMaterial, check_settings};

/// What the name of a dead-letter topic ends in.
const DEAD_LETTER_SUFFIX: &str = ".dlq";

/// The longest topic name Kafka takes.
const MAX_NAME: usize = 249;

/// How much larger than the records of its topic those of a dead-letter topic may be: room
/// for the headers that a dead-letter copy has in addition.
const DEAD_LETTER_ROOM: i64 = 64 * 1024;

/// The pause between two looks at a topic that was just created.
const LOOK_AGAIN: Duration = Duration::from_millis(50);

/// The dead-letter topic of `topic`, or `None` when it is one itself.
pub(super) fn dead_letter_topic(topic: &str) -> Option<String> {
    (!topic.ends_with(DEAD_LETTER_SUFFIX)).then(|| format!("{topic}{DEAD_LETTER_SUFFIX}"))
}

/// Refuses a name that Kafka does not take, for the topic or for its dead-letter topic.
pub(super) fn check_name(topic: &str) -> Result<(), KafkaError> {
    let legal = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    let longest = dead_letter_topic(topic).map_or(topic.len(), |name| name.len());
    if matches!(topic, "" | "." | "..") || !topic.chars().all(legal) || longest > MAX_NAME {
        return Err(KafkaError::InvalidTopic);
    }
    Ok(())
}

/// Checks that `topics` and their dead-letter topics exist, and with `kafka.declare` creates
/// the missing ones. It blocks; each answer of the cluster is limited by `connect-timeout`.
pub(super) fn prepare(
    settings: &KafkaSettings,
    tls: &TlsMaterial,
    topics: &[&str],
    runtime: &Handle,
) -> Result<(), KafkaError> {
    check_settings(settings, tls)?;
    let config = client_config(settings, tls);
    // Looking up a topic with a consumer never creates it.
    let consumer: BaseConsumer<LogContext> = config
        .create_with_context(LogContext::new(settings))
        .map_err(|_| creation_error(settings.tls))?;
    let cluster = Cluster {
        settings,
        config,
        consumer,
        runtime,
    };
    let result = cluster.prepare(topics);
    serve_log(&cluster.consumer);
    result
}

struct Cluster<'a> {
    settings: &'a KafkaSettings,
    config: ClientConfig,
    consumer: BaseConsumer<LogContext>,
    runtime: &'a Handle,
}

impl Cluster<'_> {
    fn prepare(&self, topics: &[&str]) -> Result<(), KafkaError> {
        // Every dead-letter topic with the topic it belongs to, once, also when it has a
        // listener as well.
        let mut dead_letters = BTreeMap::new();
        let mut missing = Vec::new();
        for &topic in topics {
            if let Some(origin) = topic.strip_suffix(DEAD_LETTER_SUFFIX) {
                dead_letters.insert(topic.to_owned(), origin);
                continue;
            }
            dead_letters.extend(dead_letter_topic(topic).map(|name| (name, topic)));
            if !self.exists(topic)? {
                missing.push(topic);
            }
        }
        let mut missing_dead_letters = Vec::new();
        for (name, origin) in &dead_letters {
            if !self.exists(name)? {
                missing_dead_letters.push((name.as_str(), *origin));
            }
        }
        if missing.is_empty() && missing_dead_letters.is_empty() {
            return Ok(());
        }
        if !self.settings.declare {
            let dead_letters = missing_dead_letters.iter().map(|(name, _)| *name);
            for topic in missing.iter().copied().chain(dead_letters) {
                tracing::error!(
                    target: TARGET,
                    topic,
                    "the Kafka topic does not exist, and kafka.declare is off"
                );
            }
            return Err(KafkaError::Topic);
        }
        let admin: AdminClient<LogContext> = self
            .config
            .clone()
            .set("allow.auto.create.topics", "false")
            .create_with_context(LogContext::new(self.settings))
            .map_err(|_| creation_error(self.settings.tls))?;
        for topic in missing {
            self.create(&admin, topic, &[])?;
        }
        for (name, origin) in missing_dead_letters {
            let size = if self.exists(origin)? {
                let largest = i64::from(i32::MAX);
                let size = self.max_message_bytes(&admin, origin)? + DEAD_LETTER_ROOM;
                Some(size.min(largest).to_string())
            } else {
                // Only the dead-letter topic has a listener, and nothing to measure by.
                None
            };
            let mut config = vec![("retention.ms", "-1"), ("retention.bytes", "-1")];
            config.extend(size.as_deref().map(|size| ("max.message.bytes", size)));
            self.create(&admin, name, &config)?;
        }
        Ok(())
    }

    fn exists(&self, topic: &str) -> Result<bool, KafkaError> {
        let metadata = self
            .consumer
            .fetch_metadata(Some(topic), self.settings.connect_timeout)
            .map_err(|_| KafkaError::Connect)?;
        let found = metadata.topics().iter().find(|found| found.name() == topic);
        match found.map(|found| found.error()) {
            None | Some(Some(RDKafkaRespErr::RD_KAFKA_RESP_ERR_UNKNOWN_TOPIC_OR_PART)) => Ok(false),
            // A partition without a leader is a matter of time.
            Some(None | Some(RDKafkaRespErr::RD_KAFKA_RESP_ERR_LEADER_NOT_AVAILABLE)) => Ok(true),
            Some(Some(error)) => Err(refused(topic, "looked up", error.into())),
        }
    }

    /// Creates `topic` with one partition and the replication the cluster has as its default.
    fn create(
        &self,
        admin: &AdminClient<LogContext>,
        topic: &str,
        config: &[(&str, &str)],
    ) -> Result<(), KafkaError> {
        let new = NewTopic::new(topic, 1, TopicReplication::Fixed(-1));
        let new = config
            .iter()
            .fold(new, |new, (key, value)| new.set(key, value));
        let answer = self
            .runtime
            .block_on(admin.create_topics([&new], &self.options()));
        let results = answer.map_err(|error| failed(topic, "created", &error))?;
        for result in results {
            match result {
                // Another instance can be faster.
                Ok(_) | Err((_, RDKafkaErrorCode::TopicAlreadyExists)) => {}
                Err((_, code)) => return Err(refused(topic, "created", code)),
            }
        }
        tracing::info!(target: TARGET, topic, "Kafka topic created");
        // The brokers learn of it one after another. A consumer that subscribes earlier would
        // find it only at its next refresh.
        self.within(|| self.exists(topic).map(|exists| exists.then_some(())))
    }

    /// The largest record that `topic` takes.
    fn max_message_bytes(
        &self,
        admin: &AdminClient<LogContext>,
        topic: &str,
    ) -> Result<i64, KafkaError> {
        self.within(|| {
            let specifier = ResourceSpecifier::Topic(topic);
            let answer = self
                .runtime
                .block_on(admin.describe_configs([&specifier], &self.options()));
            let results = answer.map_err(|error| failed(topic, "described", &error))?;
            match results.into_iter().next() {
                Some(Ok(resource)) => max_message_bytes(&resource)
                    .map(Some)
                    .ok_or(KafkaError::Topic),
                // The broker that was asked does not know the new topic yet.
                Some(Err(RDKafkaErrorCode::UnknownTopicOrPartition)) | None => Ok(None),
                Some(Err(code)) => Err(refused(topic, "described", code)),
            }
        })
    }

    /// Asks until there is an answer, for at most `connect-timeout`.
    fn within<T>(&self, ask: impl Fn() -> Result<Option<T>, KafkaError>) -> Result<T, KafkaError> {
        let started = Instant::now();
        loop {
            if let Some(answer) = ask()? {
                return Ok(answer);
            }
            if started.elapsed() >= self.settings.connect_timeout {
                return Err(KafkaError::Topic);
            }
            std::thread::sleep(LOOK_AGAIN);
        }
    }

    fn options(&self) -> AdminOptions {
        let limit = Some(self.settings.connect_timeout);
        AdminOptions::new()
            .request_timeout(limit)
            .operation_timeout(limit)
    }
}

fn max_message_bytes(resource: &ConfigResource) -> Option<i64> {
    let entry = resource.get("max.message.bytes")?;
    entry.value.as_ref()?.parse().ok()
}

/// Logs the code only: the text of the client library stays out of the log and the error.
fn refused(topic: &str, what: &str, code: RDKafkaErrorCode) -> KafkaError {
    tracing::error!(target: TARGET, topic, ?code, "the Kafka topic could not be {what}");
    KafkaError::Topic
}

fn failed(topic: &str, what: &str, error: &ClientError) -> KafkaError {
    let code = error.rdkafka_error_code();
    tracing::error!(target: TARGET, topic, ?code, "the Kafka topic could not be {what}");
    KafkaError::Topic
}
