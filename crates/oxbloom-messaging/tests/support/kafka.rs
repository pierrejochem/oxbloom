//! Topics on the test cluster (`OXBLOOM_TEST_KAFKA_SERVERS`): made with unique names, read back
//! and deleted.
//!
//! Its own module file, so that tests without `amqp` can use it: `#[path]`-include it.

// Each test binary uses a part of this module.
#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rdkafka::ClientConfig;
use rdkafka::admin::{AdminClient, AdminOptions, NewTopic, TopicReplication};
use rdkafka::client::DefaultClientContext;
use rdkafka::consumer::{BaseConsumer, Consumer};
use rdkafka::message::{Message, OwnedMessage};
use rdkafka::{Offset, TopicPartitionList};

/// How long the cluster gets for one request of a test.
const TIMEOUT: Duration = Duration::from_secs(20);

/// The plaintext listener of the test cluster, from `OXBLOOM_TEST_KAFKA_SERVERS`.
pub fn servers() -> String {
    std::env::var("OXBLOOM_TEST_KAFKA_SERVERS").expect("OXBLOOM_TEST_KAFKA_SERVERS is not set")
}

/// A topic name that no other test and no other run uses. It creates nothing.
pub fn unique_topic() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("oxbloom-test-{}-{nanos}-{number}", std::process::id())
}

fn config() -> ClientConfig {
    let mut config = ClientConfig::new();
    config.set("bootstrap.servers", servers());
    config
}

fn admin() -> AdminClient<DefaultClientContext> {
    config().create().unwrap()
}

/// A consumer that reads assigned partitions and commits nothing.
fn reader() -> BaseConsumer {
    config()
        .set("group.id", unique_topic())
        .set("enable.auto.commit", "false")
        .create()
        .unwrap()
}

/// A topic of the test's own. [`Topic::delete`] removes it.
pub struct Topic {
    pub name: String,
    partitions: i32,
}

impl Topic {
    /// Creates a topic with a unique name and `partitions` partitions.
    pub async fn create(partitions: i32) -> Self {
        Self::create_with(partitions, &[]).await
    }

    /// Creates a topic with the topic configuration `config`.
    pub async fn create_with(partitions: i32, config: &[(&str, &str)]) -> Self {
        let name = unique_topic();
        let mut topic = NewTopic::new(&name, partitions, TopicReplication::Fixed(1));
        for (key, value) in config {
            topic = topic.set(key, value);
        }
        let options = AdminOptions::new().operation_timeout(Some(TIMEOUT));
        for result in admin().create_topics([&topic], &options).await.unwrap() {
            result.unwrap();
        }
        Self { name, partitions }
    }

    /// Every record of the topic, partition by partition.
    pub fn records(&self) -> Vec<OwnedMessage> {
        let consumer = reader();
        let mut assignment = TopicPartitionList::new();
        let mut left = 0;
        for partition in 0..self.partitions {
            assignment
                .add_partition_offset(&self.name, partition, Offset::Beginning)
                .unwrap();
            let (low, high) = consumer
                .fetch_watermarks(&self.name, partition, TIMEOUT)
                .unwrap();
            left += high - low;
        }
        consumer.assign(&assignment).unwrap();
        let deadline = Instant::now() + TIMEOUT;
        let mut records = Vec::new();
        while left > 0 {
            assert!(Instant::now() < deadline, "{left} records did not arrive");
            if let Some(message) = consumer.poll(Duration::from_millis(100)) {
                records.push(message.unwrap().detach());
                left -= 1;
            }
        }
        records.sort_by_key(|record| (record.partition(), record.offset()));
        records
    }

    pub async fn delete(self) {
        let options = AdminOptions::new();
        let _ = admin().delete_topics(&[&self.name], &options).await;
    }
}

/// Whether the cluster has a topic named `name`. It asks for all topics, so that the question
/// cannot create one.
pub fn topic_exists(name: &str) -> bool {
    let metadata = reader().fetch_metadata(None, TIMEOUT).unwrap();
    metadata.topics().iter().any(|topic| topic.name() == name)
}
