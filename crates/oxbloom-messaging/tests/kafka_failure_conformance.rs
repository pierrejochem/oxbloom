//! Failing records of the Kafka listener container, against the cluster of `compose.test.yaml`
//! (`OXBLOOM_TEST_KAFKA_SERVERS`, see `make test-db`): retries and dead-letter topics.
#![cfg(feature = "kafka")]

#[path = "support/kafka.rs"]
mod support;

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use oxbloom_config::Config;
use oxbloom_messaging::kafka::{
    HandlerError, KafkaSettings, Listener, ListenerContainer, Record, TlsMaterial,
};
use rdkafka::message::{Message, OwnedHeaders};
use support::{
    RawHeader, Topic, headers_of, raw_headers, servers, set_topic_config, topic_exists,
    unique_topic,
};
use tracing::Level;

/// How long the cluster and the group get for one step.
const LIMIT: Duration = Duration::from_secs(60);

/// How long nothing more must happen.
const QUIET: Duration = Duration::from_secs(2);

/// Every event of this test binary, with its fields as a text. The consumers are threads of their
/// own, so the subscriber is the global one, and a test looks for the name of its topic.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<(Level, String)>>>);

impl Events {
    fn collect() -> Self {
        static EVENTS: OnceLock<Events> = OnceLock::new();
        let events = EVENTS.get_or_init(|| {
            let events = Events::default();
            tracing::subscriber::set_global_default(events.clone()).unwrap();
            events
        });
        events.clone()
    }

    /// The errors about `topic` itself.
    fn errors(&self, topic: &str) -> Vec<String> {
        let field = format!("topic={topic:?} ");
        let events = self.0.lock().unwrap();
        let errors = events.iter().filter(|(level, _)| *level == Level::ERROR);
        errors
            .filter(|(_, text)| text.contains(&field))
            .map(|(_, text)| text.clone())
            .collect()
    }

    fn contain(&self, text: &str) -> bool {
        self.0.lock().unwrap().iter().any(|(_, e)| e.contains(text))
    }
}

impl tracing::Subscriber for Events {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut text = String::new();
        event.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                text.push_str(&format!("{field}={value:?} "));
            },
        );
        let level = *event.metadata().level();
        self.0.lock().unwrap().push((level, text));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Every run of the handler.
#[derive(Clone, Default)]
struct Runs(Arc<Mutex<Vec<Run>>>);

#[derive(Clone)]
struct Run {
    at: Instant,
    partition: i32,
    offset: i64,
}

impl Runs {
    fn all(&self) -> Vec<Run> {
        self.0.lock().unwrap().clone()
    }

    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    fn offsets(&self) -> Vec<i64> {
        self.all().iter().map(|run| run.offset).collect()
    }

    /// A listener whose handler answers with `result`.
    fn listener(
        &self,
        topic: &str,
        result: impl Fn(&Record) -> Result<(), HandlerError> + Send + Sync + 'static,
    ) -> Listener {
        let (runs, result) = (self.clone(), Arc::new(result));
        Listener::new("Test::on_record", topic, move |record| {
            let (runs, result) = (runs.clone(), result.clone());
            async move {
                runs.0.lock().unwrap().push(Run {
                    at: Instant::now(),
                    partition: record.partition(),
                    offset: record.offset(),
                });
                result(&record)
            }
        })
    }
}

fn failure() -> Result<(), HandlerError> {
    Err(HandlerError::Failed("the text of the error".to_owned()))
}

/// The body as a number, or [`HandlerError::Decode`], as the generated code of a listener does.
fn decoded(record: &Record) -> Result<(), HandlerError> {
    let decoded: Result<usize, _> = serde_json::from_slice(record.body());
    decoded.map(drop).map_err(|_| HandlerError::Decode)
}

fn settings(group: &str, attempts: u32, delay: Duration) -> KafkaSettings {
    let toml = format!(
        "[kafka]\nbootstrap-servers = \"{}\"\ngroup-id = \"{group}\"",
        servers()
    );
    let mut settings = KafkaSettings::from_config(&Config::from_str(&toml).unwrap()).unwrap();
    (settings.retry_attempts, settings.retry_delay) = (attempts, delay);
    settings
}

async fn start(settings: KafkaSettings, listener: Listener) -> ListenerContainer {
    Events::collect();
    let container =
        ListenerContainer::new(settings, TlsMaterial::default(), vec![listener]).unwrap();
    container.start().await.unwrap();
    container
}

async fn eventually(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !condition() {
        assert!(Instant::now() < deadline, "not in time: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The offsets that a new container of `group` receives until nothing more comes.
async fn rest_of(group: &str, topic: &str) -> Vec<i64> {
    let runs = Runs::default();
    let settings = settings(group, 1, Duration::ZERO);
    let container = start(settings, runs.listener(topic, |_| Ok(()))).await;
    eventually("the group is joined", || container.is_subscribed()).await;
    tokio::time::sleep(QUIET).await;
    container.stop().await;
    runs.offsets()
}

fn dead_letters_of(topic: &Topic) -> Topic {
    Topic::declared(format!("{}.dlq", topic.name))
}

fn header(name: &str, value: &str) -> RawHeader {
    (name.into(), Some(value.into()))
}

/// The headers that a dead-letter copy has in addition.
fn origin(topic: &str, partition: i32, offset: i64) -> [RawHeader; 3] {
    [
        header("x-oxbloom-original-topic", topic),
        header("x-oxbloom-original-partition", &partition.to_string()),
        header("x-oxbloom-original-offset", &offset.to_string()),
    ]
}

/// Text that no compression makes much smaller.
fn noise(length: usize) -> String {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let next = |_| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        char::from(b'!' + (state >> 32) as u8 % 90)
    };
    (0..length).map(next).collect()
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_failing_record_runs_retry_attempts_times_then_goes_to_dlq() {
    let topic = Topic::create(1).await;
    let headers = [header("tenant", "a"), header("trace", "7")];
    let (key, body) = (b"the-key-4711".as_slice(), b"the-body-4711".as_slice());
    topic
        .publish_bytes(Some(key), Some(body), raw_headers(&headers))
        .await;
    let group = unique_topic();
    let delay = Duration::from_secs(1);
    let runs = Runs::default();
    let listener = runs.listener(&topic.name, |_| failure());
    let container = start(settings(&group, 3, delay), listener).await;
    let dead_letters = dead_letters_of(&topic);
    eventually("the copy is there", || !dead_letters.records().is_empty()).await;
    tokio::time::sleep(QUIET).await;
    container.stop().await;

    let all = runs.all();
    assert_eq!(all.len(), 3);
    for pair in all.windows(2) {
        let pause = pair[1].at - pair[0].at;
        assert!(pause >= delay, "{pause:?}");
        assert!(pause < delay * 2, "{pause:?}");
    }
    let copies = dead_letters.records();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].key(), Some(key));
    assert_eq!(copies[0].payload(), Some(body));
    // Exactly these, so none holds the text of the error.
    let expected = [headers.as_slice(), &origin(&topic.name, 0, 0)].concat();
    assert_eq!(headers_of(&copies[0]), expected);
    let events = Events::collect();
    assert_eq!(events.errors(&topic.name).len(), 3);
    assert!(!events.contain("the-key-4711"));
    assert!(!events.contain("the-body-4711"));
    assert_eq!(rest_of(&group, &topic.name).await, [0_i64; 0]);
    dead_letters.delete().await;
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_panic_counts_as_a_failure() {
    let topic = Topic::create(1).await;
    topic.publish_to(0, "0").await;
    topic.publish_to(0, "1").await;
    let runs = Runs::default();
    let listener = runs.listener(&topic.name, |record| {
        assert_ne!(record.offset(), 0, "a test panic");
        Ok(())
    });
    let retries = settings(&unique_topic(), 2, Duration::from_millis(200));
    let container = start(retries, listener).await;
    eventually("the next record runs", || runs.count() >= 3).await;
    container.stop().await;
    assert_eq!(runs.offsets(), [0, 0, 1]);
    let dead_letters = dead_letters_of(&topic);
    let copies = dead_letters.records();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].payload(), Some(b"0".as_slice()));
    dead_letters.delete().await;
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_the_next_record_of_the_partition_waits_for_the_retries() {
    let topic = Topic::create(1).await;
    for body in ["0", "1", "2"] {
        topic.publish_to(0, body).await;
    }
    let runs = Runs::default();
    // The second run succeeds.
    let listener = {
        let earlier = runs.clone();
        runs.listener(&topic.name, move |record| {
            match (record.offset(), earlier.count()) {
                (0, 1) => failure(),
                _ => Ok(()),
            }
        })
    };
    let group = unique_topic();
    let delay = Duration::from_secs(1);
    let container = start(settings(&group, 3, delay), listener).await;
    eventually("every record has run", || runs.count() >= 4).await;
    container.stop().await;
    assert_eq!(runs.offsets(), [0, 0, 1, 2]);
    let dead_letters = dead_letters_of(&topic);
    assert!(dead_letters.records().is_empty());
    assert_eq!(rest_of(&group, &topic.name).await, [0_i64; 0]);
    dead_letters.delete().await;
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_another_partition_runs_while_one_waits() {
    let topic = Topic::create(2).await;
    let runs = Runs::default();
    let listener = runs.listener(&topic.name, |record| match record.partition() {
        0 => failure(),
        _ => Ok(()),
    });
    let delay = Duration::from_secs(8);
    let container = start(settings(&unique_topic(), 2, delay), listener).await;
    topic.publish_to(0, "0").await;
    eventually("the record fails", || runs.count() == 1).await;
    // Published only now, so they are fetched while the other partition waits.
    for _ in 0..5 {
        topic.publish_to(1, "1").await;
    }
    eventually("the record runs again", || {
        runs.all().iter().filter(|run| run.partition == 0).count() == 2
    })
    .await;
    container.stop().await;
    let order: Vec<_> = runs.all().iter().map(|run| run.partition).collect();
    assert_eq!(order, [0, 1, 1, 1, 1, 1, 0]);
    dead_letters_of(&topic).delete().await;
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_an_undecodable_record_goes_to_dlq_without_retries() {
    let topic = Topic::create(1).await;
    type Bytes = Option<&'static [u8]>;
    let sent: [(Bytes, Bytes); 4] = [
        (Some(b"k"), Some(b"no number")),
        // Without a body, as a compacted topic has it, and one that is only empty.
        (Some(b"k"), None),
        (Some(b""), Some(b"")),
        (None, None),
    ];
    for (key, body) in sent {
        topic.publish_bytes(key, body, OwnedHeaders::new()).await;
    }
    topic.publish_to(0, "5").await;
    let group = unique_topic();
    let runs = Runs::default();
    // A retry would come after the limit of the test.
    let retries = settings(&group, 3, LIMIT * 2);
    let container = start(retries, runs.listener(&topic.name, decoded)).await;
    eventually("the next record runs", || runs.offsets().contains(&4)).await;
    container.stop().await;
    assert_eq!(runs.offsets(), [0, 1, 2, 3, 4]);
    let dead_letters = dead_letters_of(&topic);
    let copies = dead_letters.records();
    let copied: Vec<_> = copies.iter().map(|c| (c.key(), c.payload())).collect();
    assert_eq!(copied, sent);
    for (offset, copy) in copies.iter().enumerate() {
        let expected = origin(&topic.name, 0, offset as i64);
        assert_eq!(headers_of(copy), expected);
    }
    assert_eq!(rest_of(&group, &topic.name).await, [0_i64; 0]);
    dead_letters.delete().await;
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_non_utf8_and_repeated_headers_are_copied_unchanged() {
    let topic = Topic::create(1).await;
    let headers: Vec<RawHeader> = vec![
        header("tenant", "a"),
        (b"\xff\xfename".to_vec(), Some(b"first".to_vec())),
        header("tenant", "b"),
        (b"binary".to_vec(), Some(b"\x00\xff\xfe\x00".to_vec())),
        (b"\xff\xfename".to_vec(), Some(b"\xc3\x28".to_vec())),
        (b"absent".to_vec(), None),
        (b"empty".to_vec(), Some(Vec::new())),
        (Vec::new(), Some(b"no name".to_vec())),
        // As in a record that was a dead letter before.
        header("x-oxbloom-original-offset", "99"),
    ];
    topic
        .publish_bytes(None, Some(b"x"), raw_headers(&headers))
        .await;
    let runs = Runs::default();
    let listener = runs.listener(&topic.name, |record| {
        assert_eq!(record.header("tenant"), Some("b"));
        for name in ["binary", "absent", "missing"] {
            assert_eq!(record.header(name), None, "{name}");
        }
        assert_eq!(record.header("empty"), Some(""));
        Err(HandlerError::Decode)
    });
    // A failed assertion would be a second run.
    let retries = settings(&unique_topic(), 2, Duration::ZERO);
    let container = start(retries, listener).await;
    let dead_letters = dead_letters_of(&topic);
    eventually("the copy is there", || !dead_letters.records().is_empty()).await;
    container.stop().await;
    assert_eq!(runs.count(), 1);
    let expected = [headers.as_slice(), &origin(&topic.name, 0, 0)].concat();
    assert_eq!(headers_of(&dead_letters.records()[0]), expected);
    dead_letters.delete().await;
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_failed_dlq_publish_holds_the_partition_and_repeats_only_the_publish() {
    let topic = Topic::create(2).await;
    let name = format!("{}.dlq", topic.name);
    let dead_letters = Topic::create_named(name, 1, &[("max.message.bytes", "200")]).await;
    let body = noise(2000);
    topic.publish_to(0, &body).await;
    topic.publish_to(0, "1").await;
    let group = unique_topic();
    let runs = Runs::default();
    let listener = runs.listener(&topic.name, |record| match record.body().len() {
        1 => Ok(()),
        _ => failure(),
    });
    let retries = settings(&group, 2, Duration::from_millis(200));
    let container = start(retries, listener).await;
    let events = Events::collect();
    let refused = || {
        let errors = events.errors(&topic.name);
        let refused = |text: &&String| text.contains("dead-letter topic");
        errors.iter().filter(refused).count()
    };
    eventually("the publish is repeated", || refused() >= 3).await;
    assert_eq!(runs.offsets(), [0, 0]);
    // The other partition is not held.
    topic.publish_to(1, "1").await;
    eventually("the other partition runs", || runs.count() == 3).await;
    assert_eq!(runs.all()[2].partition, 1);
    assert!(container.is_subscribed());

    set_topic_config(&dead_letters.name, "max.message.bytes", "100000").await;
    eventually("the next record runs", || runs.count() == 4).await;
    container.stop().await;
    let last = &runs.all()[3];
    assert_eq!((last.partition, last.offset), (0, 1));
    let copies = dead_letters.records();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].payload(), Some(body.as_bytes()));
    assert_eq!(rest_of(&group, &topic.name).await, [0_i64; 0]);
    dead_letters.delete().await;
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_record_without_a_confirmed_copy_comes_again() {
    let topic = Topic::create(1).await;
    let name = format!("{}.dlq", topic.name);
    let dead_letters = Topic::create_named(name, 1, &[("max.message.bytes", "200")]).await;
    topic.publish_to(0, &noise(2000)).await;
    topic.publish_to(0, "1").await;
    let group = unique_topic();
    let runs = Runs::default();
    let listener = runs.listener(&topic.name, |_| Err(HandlerError::Decode));
    let container = start(settings(&group, 1, LIMIT), listener).await;
    let events = Events::collect();
    // The failure of the handler, and the one of the copy.
    eventually("the copy is refused", || {
        events.errors(&topic.name).len() == 2
    })
    .await;
    container.stop().await;
    assert_eq!(runs.offsets(), [0]);
    assert_eq!(rest_of(&group, &topic.name).await, [0, 1]);
    dead_letters.delete().await;
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_record_as_large_as_its_topic_takes_goes_to_dlq() {
    let topic = Topic::create(1).await;
    // The default limit of a topic is 1,048,588 bytes, the framing of the record included, and
    // the default limit of `librdkafka` is 1,000,000.
    let large = noise(1_048_400);
    // The limit is for the compressed size.
    let compressible = "x".repeat(5_000_000);
    for body in [&large, &compressible] {
        topic
            .publish_bytes(None, Some(body.as_bytes()), OwnedHeaders::new())
            .await;
    }
    let runs = Runs::default();
    let listener = runs.listener(&topic.name, |_| Err(HandlerError::Decode));
    let once = settings(&unique_topic(), 1, Duration::ZERO);
    let container = start(once, listener).await;
    let dead_letters = dead_letters_of(&topic);
    eventually("the copies are there", || dead_letters.records().len() == 2).await;
    container.stop().await;
    let copies = dead_letters.records();
    // Not `assert_eq`, which would print them.
    assert!(copies[0].payload() == Some(large.as_bytes()));
    assert!(copies[1].payload() == Some(compressible.as_bytes()));
    dead_letters.delete().await;
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_dlq_listener_keeps_a_failing_record() {
    let topic = Topic::create_named(format!("{}.dlq", unique_topic()), 1, &[]).await;
    topic.publish_to(0, "0").await;
    topic.publish_to(0, "1").await;
    let group = unique_topic();
    let runs = Runs::default();
    let listener = {
        let earlier = runs.clone();
        runs.listener(&topic.name, move |_| match earlier.count() {
            2 => panic!("a test panic"),
            1..=4 => failure(),
            _ => Ok(()),
        })
    };
    let delay = Duration::from_millis(300);
    let container = start(settings(&group, 2, delay), listener).await;
    eventually("the next record runs", || runs.count() >= 6).await;
    container.stop().await;
    assert_eq!(runs.offsets(), [0, 0, 0, 0, 0, 1]);
    // The pauses double.
    for (pair, factor) in runs.all()[..5].windows(2).zip([1, 2, 4, 8]) {
        let pause = pair[1].at - pair[0].at;
        assert!(pause >= delay * factor, "{factor}: {pause:?}");
    }
    assert!(!topic_exists(&format!("{}.dlq", topic.name)));
    assert_eq!(rest_of(&group, &topic.name).await, [0_i64; 0]);
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_dlq_listener_skips_an_undecodable_record() {
    let topic = Topic::create_named(format!("{}.dlq", unique_topic()), 1, &[]).await;
    topic.publish_to(0, "no number").await;
    topic.publish_to(0, "1").await;
    let group = unique_topic();
    let runs = Runs::default();
    let retries = settings(&group, 3, Duration::from_millis(100));
    let container = start(retries, runs.listener(&topic.name, decoded)).await;
    eventually("the next record runs", || runs.count() >= 2).await;
    tokio::time::sleep(QUIET).await;
    container.stop().await;
    assert_eq!(runs.offsets(), [0, 1]);
    let errors = Events::collect().errors(&topic.name);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(!errors[0].contains("no number"), "{errors:?}");
    assert!(!topic_exists(&format!("{}.dlq", topic.name)));
    assert_eq!(rest_of(&group, &topic.name).await, [0_i64; 0]);
    // It stays stored.
    assert_eq!(topic.records().len(), 2);
    topic.delete().await;
}
