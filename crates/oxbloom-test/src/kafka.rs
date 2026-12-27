//! `TestKafka`: topics and groups of its own on a Kafka cluster for a test.

use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rdkafka::ClientConfig;
use rdkafka::admin::{AdminClient, AdminOptions};
use rdkafka::client::DefaultClientContext;
use rdkafka::error::RDKafkaErrorCode;

use crate::names::{toml_basic_string, unique_suffix};

/// The environment variable with the bootstrap servers of the cluster.
const SERVERS_ENV: &str = "OXBLOOM_TEST_KAFKA_SERVERS";

/// The limit of the whole of [`TestKafka::close`].
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

/// The pause before a group without a coordinator is asked for again.
const LOOK_AGAIN: Duration = Duration::from_millis(100);

/// The limit of one deletion request, below [`CLOSE_TIMEOUT`].
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);

/// Topic and group names for one test on the Kafka cluster whose bootstrap servers are in
/// `OXBLOOM_TEST_KAFKA_SERVERS`.
///
/// `make test-db` starts such a cluster. Tests share it: each topic and group has a unique name,
/// and [`close`](TestKafka::close) deletes only the topics that [`topic`](TestKafka::topic)
/// named, with their dead-letter topics, and the groups that [`group`](TestKafka::group) named.
/// Neither `Debug` nor any message of this type shows the servers.
///
/// Call `close` at the end of a test, after the listeners have stopped: a group with a member is
/// not deleted. There is no cleanup on drop, so a test that panics before `close` leaves its
/// topics and groups on the cluster.
///
/// The cluster is reached without TLS and without SASL.
///
/// # Examples
///
/// ```no_run
/// // Needs a cluster: run `make test-db` or set OXBLOOM_TEST_KAFKA_SERVERS.
/// use oxbloom_boot::KafkaAutoConfiguration;
/// use oxbloom_messaging::kafka::KafkaTemplate;
/// use oxbloom_test::{ContextRunner, TestKafka};
///
/// # async fn run() {
/// let kafka = TestKafka::from_env();
/// ContextRunner::new()
///     .config_str(format!(
///         "{}group-id = \"{}\"\n",
///         kafka.config_snippet(),
///         kafka.group()
///     ))
///     .auto_configuration::<KafkaAutoConfiguration>()
///     .run(|view| assert!(view.contains::<KafkaTemplate>()))
///     .await;
/// kafka.close().await;
/// # }
/// ```
pub struct TestKafka {
    servers: String,
    topics: Mutex<Vec<String>>,
    groups: Mutex<Vec<String>>,
}

impl fmt::Debug for TestKafka {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestKafka")
            .field("servers", &"<redacted>")
            .field("topics", &*lock(&self.topics))
            .field("groups", &*lock(&self.groups))
            .finish()
    }
}

/// Reads the servers variable; the panic names the variable and never the value.
fn server_list(var: &str) -> String {
    std::env::var(var).unwrap_or_else(|_| {
        panic!("the environment variable {var} is not set; run `make test-db` or set it to the bootstrap servers of a Kafka cluster")
    })
}

fn lock(names: &Mutex<Vec<String>>) -> MutexGuard<'_, Vec<String>> {
    // A push cannot leave the list half done.
    names.lock().unwrap_or_else(PoisonError::into_inner)
}

impl TestKafka {
    /// Takes the cluster from `OXBLOOM_TEST_KAFKA_SERVERS`. It does not connect.
    ///
    /// # Panics
    ///
    /// Panics naming the variable when it is not set.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a cluster: run `make test-db` or set OXBLOOM_TEST_KAFKA_SERVERS.
    /// # async fn run() {
    /// let kafka = oxbloom_test::TestKafka::from_env();
    /// kafka.close().await;
    /// # }
    /// ```
    pub fn from_env() -> TestKafka {
        TestKafka::with_servers(server_list(SERVERS_ENV))
    }

    fn with_servers(servers: String) -> TestKafka {
        TestKafka {
            servers,
            topics: Mutex::default(),
            groups: Mutex::default(),
        }
    }

    /// A new topic name that ends in `name`, different at every call. It creates nothing;
    /// [`close`](TestKafka::close) deletes the topic and `<topic>.dlq`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a cluster: run `make test-db` or set OXBLOOM_TEST_KAFKA_SERVERS.
    /// let kafka = oxbloom_test::TestKafka::from_env();
    /// let topic = kafka.topic("orders");
    /// assert!(topic.starts_with("oxbloom-test.") && topic.ends_with(".orders"));
    /// ```
    pub fn topic(&self, name: &str) -> String {
        let topic = format!("oxbloom-test.{}.{name}", unique_suffix());
        lock(&self.topics).push(topic.clone());
        topic
    }

    /// A new consumer group name, different at every call. It creates nothing;
    /// [`close`](TestKafka::close) deletes the group.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a cluster: run `make test-db` or set OXBLOOM_TEST_KAFKA_SERVERS.
    /// let kafka = oxbloom_test::TestKafka::from_env();
    /// assert_ne!(kafka.group(), kafka.group());
    /// ```
    pub fn group(&self) -> String {
        let group = format!("oxbloom-test.{}", unique_suffix());
        lock(&self.groups).push(group.clone());
        group
    }

    /// A `[kafka]` section for [`ContextRunner::config_str`](crate::ContextRunner::config_str)
    /// with the servers of the cluster. It has no `group-id`, which listeners need: add one with
    /// [`group`](TestKafka::group). Plain `kafka` keys and further tables can follow it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a cluster: run `make test-db` or set OXBLOOM_TEST_KAFKA_SERVERS.
    /// let kafka = oxbloom_test::TestKafka::from_env();
    /// let toml = format!("{}group-id = \"{}\"\n", kafka.config_snippet(), kafka.group());
    /// assert!(toml.starts_with("[kafka]\nbootstrap-servers = \""));
    /// ```
    pub fn config_snippet(&self) -> String {
        format!(
            "[kafka]\nbootstrap-servers = {}\n",
            toml_basic_string(&self.servers)
        )
    }

    /// Deletes every topic that [`topic`](TestKafka::topic) named and its `<topic>.dlq`, and
    /// every group that [`group`](TestKafka::group) named, within ten seconds; one that does not
    /// exist is no failure. A failure is reported on stderr with a fixed text and the names,
    /// never with the servers.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a cluster: run `make test-db` or set OXBLOOM_TEST_KAFKA_SERVERS.
    /// # async fn run() {
    /// let kafka = oxbloom_test::TestKafka::from_env();
    /// kafka.close().await;
    /// # }
    /// ```
    pub async fn close(self) {
        let topics = std::mem::take(&mut *lock(&self.topics));
        let groups = std::mem::take(&mut *lock(&self.groups));
        if topics.is_empty() && groups.is_empty() {
            return;
        }
        let deleted =
            tokio::time::timeout(CLOSE_TIMEOUT, delete(&self.servers, &topics, &groups)).await;
        if !matches!(deleted, Ok(Some(()))) {
            eprintln!(
                "oxbloom-test: could not delete the Kafka topics {topics:?} and groups {groups:?}"
            );
        }
    }
}

/// Deletes the groups. A cluster that has just started has no coordinator for a group yet, so
/// such a group is asked for again; the limit of [`TestKafka::close`] ends that.
async fn delete_groups(
    admin: &AdminClient<DefaultClientContext>,
    options: &AdminOptions,
    names: &[&str],
) -> Option<()> {
    let mut groups = names.to_vec();
    while !groups.is_empty() {
        let results = admin.delete_groups(&groups, options).await.ok()?;
        groups.clear();
        for result in results {
            match result {
                Ok(_) | Err((_, RDKafkaErrorCode::GroupIdNotFound)) => {}
                Err((
                    group,
                    RDKafkaErrorCode::NotCoordinator
                    | RDKafkaErrorCode::CoordinatorNotAvailable
                    | RDKafkaErrorCode::CoordinatorLoadInProgress,
                )) => groups.push(*names.iter().find(|name| **name == group)?),
                Err(_) => return None,
            }
        }
        if !groups.is_empty() {
            tokio::time::sleep(LOOK_AGAIN).await;
        }
    }
    Some(())
}

/// Deletes the groups, and the topics with their dead-letter topics. `None` for any failure.
async fn delete(servers: &str, topics: &[String], groups: &[String]) -> Option<()> {
    let admin: AdminClient<DefaultClientContext> = ClientConfig::new()
        .set("bootstrap.servers", servers)
        .create()
        .ok()?;
    let options = AdminOptions::new()
        .request_timeout(Some(REQUEST_TIMEOUT))
        .operation_timeout(Some(REQUEST_TIMEOUT));
    let dead_letters: Vec<String> = topics.iter().map(|topic| format!("{topic}.dlq")).collect();
    let topics: Vec<&str> = topics
        .iter()
        .chain(&dead_letters)
        .map(String::as_str)
        .collect();
    let groups: Vec<&str> = groups.iter().map(String::as_str).collect();
    // A failure of one of the two does not stop the other.
    let (topics, groups) = tokio::join!(
        async {
            if topics.is_empty() {
                return Some(());
            }
            let results = admin.delete_topics(&topics, &options).await.ok()?;
            let gone = results.iter().all(|result| {
                matches!(
                    result,
                    Ok(_) | Err((_, RDKafkaErrorCode::UnknownTopicOrPartition))
                )
            });
            gone.then_some(())
        },
        delete_groups(&admin, &options, &groups),
    );
    topics.and(groups)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use oxbloom_config::Config;
    use oxbloom_messaging::kafka::KafkaSettings;
    use rdkafka::admin::{AdminClient, AdminOptions, NewTopic, TopicReplication};
    use rdkafka::client::DefaultClientContext;
    use rdkafka::consumer::{BaseConsumer, CommitMode, Consumer};
    use rdkafka::{ClientConfig, Offset, TopicPartitionList};

    use super::*;

    const SERVERS: &str = "127.0.0.1:1";

    #[test]
    fn debug_holds_no_address() {
        let kafka = TestKafka::with_servers(SERVERS.to_owned());
        let (topic, group) = (kafka.topic("orders"), kafka.group());
        let text = format!("{kafka:?}");
        assert!(!text.contains("127.0.0.1"), "{text}");
        assert!(text.contains(&topic) && text.contains(&group), "{text}");
    }

    #[test]
    fn topic_and_group_names_are_unique() {
        let (a, b) = (
            TestKafka::with_servers(SERVERS.to_owned()),
            TestKafka::with_servers(SERVERS.to_owned()),
        );
        let topics = [a.topic("orders"), a.topic("orders"), b.topic("orders")];
        let groups = [a.group(), a.group(), b.group()];
        for names in [&topics, &groups] {
            assert_ne!(names[0], names[1]);
            assert_ne!(names[0], names[2]);
            assert_ne!(names[1], names[2]);
        }
        for topic in &topics {
            assert!(
                topic.starts_with("oxbloom-test.") && topic.ends_with(".orders"),
                "{topic}"
            );
        }
        for group in &groups {
            assert!(group.starts_with("oxbloom-test."), "{group}");
        }
    }

    #[test]
    fn the_snippet_gives_the_servers() {
        let kafka = TestKafka::with_servers("a:9092,b:9092".to_owned());
        let toml = format!("{}group-id = \"g\"\n", kafka.config_snippet());
        let settings = KafkaSettings::from_config(&Config::from_str(&toml).unwrap()).unwrap();
        assert_eq!(settings.bootstrap_servers, "a:9092,b:9092");
        assert_eq!(settings.group_id.as_deref(), Some("g"));
    }

    #[test]
    fn a_missing_variable_panics_with_its_name() {
        let var = format!("OXBLOOM_TEST_UNSET_{}", unique_suffix());
        let payload = std::panic::catch_unwind(|| server_list(&var)).expect_err("a panic");
        let text = payload.downcast_ref::<String>().expect("a text payload");
        assert!(text.contains(&var), "{text}");
    }

    #[tokio::test]
    async fn an_unreachable_cluster_does_not_fail_close() {
        let kafka = TestKafka::with_servers(SERVERS.to_owned());
        kafka.topic("orders");
        kafka.group();
        let started = Instant::now();
        kafka.close().await;
        assert!(started.elapsed() < CLOSE_TIMEOUT + Duration::from_secs(2));
    }

    fn client(servers: &str, group: &str) -> ClientConfig {
        let mut config = ClientConfig::new();
        config
            .set("bootstrap.servers", servers)
            .set("group.id", group);
        config
    }

    /// Whether the cluster lists the topic. Asking for all topics creates none.
    fn has_topic(consumer: &BaseConsumer, topic: &str) -> bool {
        let metadata = consumer
            .fetch_metadata(None, Duration::from_secs(5))
            .expect("the cluster");
        metadata.topics().iter().any(|found| found.name() == topic)
    }

    fn has_group(consumer: &BaseConsumer, group: &str) -> bool {
        let list = consumer
            .fetch_group_list(Some(group), Duration::from_secs(5))
            .expect("the cluster");
        list.groups()
            .iter()
            .any(|found| found.name() == group && found.state() != "Dead")
    }

    /// Waits until `done`, for at most ten seconds.
    async fn eventually(what: &str, done: impl Fn() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(10), "{what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a broker: set OXBLOOM_TEST_KAFKA_SERVERS (compose.test.yaml)"]
    async fn kafka_conformance_test_kafka_cleans_up() {
        let kafka = TestKafka::from_env();
        let servers = kafka.servers.clone();
        let (orders, audit) = (kafka.topic("orders"), kafka.topic("audit"));
        let group = kafka.group();
        // Named and never created: neither is a failure.
        kafka.topic("never");
        kafka.group();
        let names = [
            orders.clone(),
            format!("{orders}.dlq"),
            audit.clone(),
            format!("{audit}.dlq"),
        ];
        // Not named by `kafka`: `close` leaves it.
        let foreign = format!("oxbloom-test-foreign.{}", unique_suffix());

        let admin: AdminClient<DefaultClientContext> =
            client(&servers, &group).create().expect("an admin client");
        let new: Vec<_> = names
            .iter()
            .chain([&foreign])
            .map(|name| NewTopic::new(name, 1, TopicReplication::Fixed(1)))
            .collect();
        let options = AdminOptions::new().operation_timeout(Some(Duration::from_secs(10)));
        for result in admin.create_topics(&new, &options).await.expect("create") {
            result.expect("created");
        }
        let consumer: BaseConsumer = client(&servers, &group).create().expect("a consumer");
        for name in names.iter().chain([&foreign]) {
            eventually(name, || has_topic(&consumer, name)).await;
        }
        // A committed offset makes the group exist.
        let mut offsets = TopicPartitionList::new();
        offsets
            .add_partition_offset(&orders, 0, Offset::Offset(0))
            .unwrap();
        consumer.commit(&offsets, CommitMode::Sync).expect("commit");
        assert!(has_group(&consumer, &group), "{group}");

        kafka.close().await;

        for name in &names {
            eventually(name, || !has_topic(&consumer, name)).await;
        }
        eventually(&group, || !has_group(&consumer, &group)).await;
        assert!(has_topic(&consumer, &foreign), "{foreign}");
        for result in admin
            .delete_topics(&[&foreign], &options)
            .await
            .expect("delete")
        {
            result.expect("deleted");
        }
    }

    #[tokio::test]
    #[ignore = "needs a broker: set OXBLOOM_TEST_KAFKA_SERVERS (compose.test.yaml)"]
    async fn kafka_conformance_a_missing_topic_or_group_is_no_failure() {
        let servers = server_list(SERVERS_ENV);
        let topics = [format!("oxbloom-test.{}.never", unique_suffix())];
        let groups = [format!("oxbloom-test.{}", unique_suffix())];
        assert_eq!(delete(&servers, &topics, &groups).await, Some(()));
    }
}
