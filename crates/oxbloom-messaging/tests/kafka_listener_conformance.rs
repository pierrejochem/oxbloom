//! The Kafka listener container against the cluster of `compose.test.yaml`
//! (`OXBLOOM_TEST_KAFKA_SERVERS`, see `make test-db`).
#![cfg(feature = "kafka")]

#[path = "support/kafka.rs"]
mod support;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oxbloom_config::Config;
use oxbloom_messaging::kafka::{
    HandlerError, KafkaError, KafkaSettings, KafkaTemplate, Listener, ListenerContainer, Record,
    TlsMaterial,
};
use support::{Proxy, Topic, delete_topics, servers, topic_config, topic_exists, unique_topic};

/// How long the cluster and the group get for one step.
const LIMIT: Duration = Duration::from_secs(60);

/// How long nothing more must happen.
const QUIET: Duration = Duration::from_secs(2);

fn settings_on(servers: &str, group: &str) -> KafkaSettings {
    let toml = format!("[kafka]\nbootstrap-servers = \"{servers}\"\ngroup-id = \"{group}\"");
    KafkaSettings::from_config(&Config::from_str(&toml).unwrap()).unwrap()
}

fn settings(group: &str) -> KafkaSettings {
    settings_on(&servers(), group)
}

fn container(settings: KafkaSettings, listener: Listener) -> ListenerContainer {
    ListenerContainer::new(settings, TlsMaterial::default(), vec![listener]).unwrap()
}

/// What the handlers received, as (partition, offset, value).
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(i32, i64, usize)>>>);

impl Seen {
    fn add(&self, record: &Record) {
        let value = serde_json::from_slice(record.body()).unwrap();
        let entry = (record.partition(), record.offset(), value);
        self.0.lock().unwrap().push(entry);
    }

    fn all(&self) -> Vec<(i32, i64, usize)> {
        self.0.lock().unwrap().clone()
    }

    fn values(&self) -> Vec<usize> {
        self.all().iter().map(|(_, _, value)| *value).collect()
    }

    fn distinct(&self) -> usize {
        self.values().into_iter().collect::<BTreeSet<_>>().len()
    }

    /// A listener that takes `pause` for each record.
    fn listener(&self, topic: &str, pause: Duration) -> Listener {
        let seen = self.clone();
        Listener::new("Test::on_record", topic, move |record| {
            let seen = seen.clone();
            async move {
                seen.add(&record);
                if !pause.is_zero() {
                    tokio::time::sleep(pause).await;
                }
                Ok(())
            }
        })
    }
}

async fn eventually(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !condition() {
        assert!(Instant::now() < deadline, "not in time: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Publishes the numbers of `values`, with the number as the key.
async fn publish(topic: &str, values: std::ops::Range<usize>) {
    let template = KafkaTemplate::new(settings("unused"), TlsMaterial::default());
    for value in values {
        let key = value.to_string();
        template
            .publish_with_key(topic, &key, &value)
            .await
            .unwrap();
    }
    template.close().await;
}

/// The values that a new container of `group` receives until nothing more comes.
async fn rest_of(group: &str, topic: &str) -> Vec<usize> {
    let seen = Seen::default();
    let container = container(settings(group), seen.listener(topic, Duration::ZERO));
    container.start().await.unwrap();
    eventually("the group is joined", || container.is_subscribed()).await;
    tokio::time::sleep(QUIET).await;
    container.stop().await;
    seen.values()
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_records_of_a_partition_run_in_order_and_are_committed() {
    const COUNT: usize = 2000;
    let topic = Topic::create(1).await;
    let group = unique_topic();
    let seen = Seen::default();
    let listening = container(settings(&group), seen.listener(&topic.name, Duration::ZERO));
    listening.start().await.unwrap();
    eventually("the group is joined", || listening.is_subscribed()).await;
    publish(&topic.name, 0..COUNT).await;
    eventually("every record has run", || seen.all().len() >= COUNT).await;
    listening.stop().await;
    assert!(!listening.is_subscribed());
    assert_eq!(seen.values(), (0..COUNT).collect::<Vec<_>>());
    assert_eq!(rest_of(&group, &topic.name).await, [0_usize; 0]);
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_new_group_reads_from_the_earliest_record() {
    let topic = Topic::create(1).await;
    publish(&topic.name, 0..3).await;
    assert_eq!(rest_of(&unique_topic(), &topic.name).await, [0, 1, 2]);
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_concurrency_limits_running_handlers() {
    let topic = Topic::create(4).await;
    // Ten seconds of work for one consumer. It learns of the second one at a heartbeat, which can
    // take 3 seconds.
    publish(&topic.name, 0..200).await;
    let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let seen = Seen::default();
    let listener = {
        let (now, most, seen) = (now.clone(), most.clone(), seen.clone());
        Listener::new("Test::on_record", topic.name.as_str(), move |record| {
            let (now, most, seen) = (now.clone(), most.clone(), seen.clone());
            async move {
                most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(50)).await;
                now.fetch_sub(1, Ordering::SeqCst);
                seen.add(&record);
                Ok(())
            }
        })
    };
    let container = container(settings(&unique_topic()), listener.concurrency(2));
    container.start().await.unwrap();
    eventually("every record has run", || seen.distinct() == 200).await;
    container.stop().await;
    assert_eq!(most.load(Ordering::SeqCst), 2);
    let partitions: BTreeSet<_> = seen
        .all()
        .iter()
        .map(|(partition, ..)| *partition)
        .collect();
    assert_eq!(partitions.len(), 4);
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_idle_consumers_count_as_subscribed() {
    let topic = Topic::create(1).await;
    let seen = Seen::default();
    let listener = seen.listener(&topic.name, Duration::ZERO).concurrency(3);
    let container = container(settings(&unique_topic()), listener);
    container.start().await.unwrap();
    eventually("every consumer is joined", || container.is_subscribed()).await;
    publish(&topic.name, 0..5).await;
    eventually("every record has run", || seen.distinct() == 5).await;
    container.stop().await;
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_listeners_on_two_topics_share_the_group() {
    let (first, second) = (Topic::create(2).await, Topic::create(2).await);
    let (one, two) = (Seen::default(), Seen::default());
    let listeners = vec![
        one.listener(&first.name, Duration::ZERO).concurrency(2),
        two.listener(&second.name, Duration::ZERO),
    ];
    let group = settings(&unique_topic());
    let container = ListenerContainer::new(group, TlsMaterial::default(), listeners).unwrap();
    container.start().await.unwrap();
    publish(&first.name, 0..20).await;
    publish(&second.name, 100..120).await;
    eventually("every record has run", || {
        one.distinct() == 20 && two.distinct() == 20
    })
    .await;
    container.stop().await;
    assert!(one.values().iter().all(|value| *value < 20));
    assert!(two.values().iter().all(|value| *value >= 100));
    first.delete().await;
    second.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_handler_longer_than_the_poll_interval_runs_once() {
    let topic = Topic::create(2).await;
    publish(&topic.name, 0..2).await;
    let group = unique_topic();
    let seen = Seen::default();
    // The shortest interval the brokers take as a session timeout is 6 seconds.
    let interval = Duration::from_secs(6);
    let listening = container(
        settings(&group),
        seen.listener(&topic.name, interval + Duration::from_secs(4)),
    )
    .with_max_poll_interval(interval);
    listening.start().await.unwrap();
    eventually("the first handler runs", || seen.all().len() == 1).await;
    let started = Instant::now();
    while started.elapsed() < interval + Duration::from_secs(2) {
        assert!(listening.is_subscribed());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    eventually("the second handler runs", || seen.all().len() == 2).await;
    listening.stop().await;
    assert_eq!(seen.distinct(), 2);
    assert_eq!(rest_of(&group, &topic.name).await, [0_usize; 0]);
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_rebalance_loses_no_record() {
    const COUNT: usize = 600;
    let topic = Topic::create(4).await;
    let group = unique_topic();
    let (one, two) = (Seen::default(), Seen::default());
    let pause = Duration::from_millis(5);
    let first = container(settings(&group), one.listener(&topic.name, pause));
    first.start().await.unwrap();
    let publishing = tokio::spawn({
        let name = topic.name.clone();
        async move { publish(&name, 0..COUNT).await }
    });
    eventually("the stream runs", || one.all().len() > 50).await;
    let second = container(settings(&group), two.listener(&topic.name, pause));
    second.start().await.unwrap();
    eventually("the second container has records", || two.all().len() > 20).await;
    eventually("both are joined", || {
        first.is_subscribed() && second.is_subscribed()
    })
    .await;
    // And back: the first one leaves.
    first.stop().await;
    publishing.await.unwrap();
    let every = || {
        let values = [one.values(), two.values()].concat();
        values.into_iter().collect::<BTreeSet<_>>().len()
    };
    eventually("every record has run", || every() == COUNT).await;
    second.stop().await;
    // In order within each partition, for each of the two.
    for seen in [&one, &two] {
        for partition in 0..4 {
            let offsets: Vec<_> = seen
                .all()
                .into_iter()
                .filter(|(of, ..)| *of == partition)
                .map(|(_, offset, _)| offset)
                .collect();
            assert!(offsets.is_sorted(), "{partition}: {offsets:?}");
        }
    }
    assert_eq!(rest_of(&group, &topic.name).await, [0_usize; 0]);
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_revoked_handler_is_waited_for() {
    let topic = Topic::create(2).await;
    let group = unique_topic();
    let (one, two) = (Seen::default(), Seen::default());
    // Longer than the heartbeat interval of 3 seconds, by which the first consumer learns of the
    // second one.
    let pause = Duration::from_secs(5);
    let first = container(settings(&group), one.listener(&topic.name, pause));
    first.start().await.unwrap();
    // The assignor moves the partition with the lowest number.
    topic.publish_to(0, "0").await;
    topic.publish_to(0, "1").await;
    eventually("the handler runs", || one.values() == [0]).await;
    let second = container(settings(&group), two.listener(&topic.name, Duration::ZERO));
    second.start().await.unwrap();
    // The first record is committed before the partition moves, so it does not run again.
    eventually("the next record runs elsewhere", || !two.all().is_empty()).await;
    assert_eq!((one.values(), two.values()), (vec![0], vec![1]));
    first.stop().await;
    second.stop().await;
    assert_eq!(rest_of(&group, &topic.name).await, [0_usize; 0]);
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_handler_past_the_revoke_limit_is_not_committed() {
    let topic = Topic::create(2).await;
    let group = unique_topic();
    let (one, two) = (Seen::default(), Seen::default());
    let (blocked, ended) = (
        Arc::new(AtomicBool::new(true)),
        Arc::new(AtomicBool::new(false)),
    );
    let listener = {
        let (one, blocked, ended) = (one.clone(), blocked.clone(), ended.clone());
        Listener::new("Test::on_record", topic.name.as_str(), move |record| {
            let (one, blocked, ended) = (one.clone(), blocked.clone(), ended.clone());
            async move {
                one.add(&record);
                while blocked.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                ended.store(true, Ordering::SeqCst);
                Ok(())
            }
        })
    };
    let mut short = settings(&group);
    short.shutdown_timeout = Duration::from_secs(1);
    let first = container(short, listener);
    first.start().await.unwrap();
    // The assignor moves the partition with the lowest number.
    topic.publish_to(0, "0").await;
    eventually("the handler blocks", || one.values() == [0]).await;
    let second = container(settings(&group), two.listener(&topic.name, Duration::ZERO));
    second.start().await.unwrap();
    eventually("the record runs elsewhere", || two.values() == [0]).await;
    // The abandoned handler was left to finish. It is the one handler of its consumer, whose
    // other partition waits for it.
    assert!(!ended.load(Ordering::SeqCst));
    topic.publish_to(1, "1").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(one.values(), [0]);
    blocked.store(false, Ordering::SeqCst);
    eventually("the other partition goes on", || one.values() == [0, 1]).await;
    assert!(ended.load(Ordering::SeqCst));
    first.stop().await;
    second.stop().await;
    assert_eq!(two.values(), [0]);
    assert_eq!(rest_of(&group, &topic.name).await, [0_usize; 0]);
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_stop_waits_for_the_handler_and_commits() {
    let topic = Topic::create(1).await;
    publish(&topic.name, 0..2).await;
    let group = unique_topic();
    let started = Seen::default();
    let ended = Arc::new(AtomicUsize::new(0));
    let listener = {
        let (started, ended) = (started.clone(), ended.clone());
        Listener::new("Test::on_record", topic.name.as_str(), move |record| {
            let (started, ended) = (started.clone(), ended.clone());
            async move {
                started.add(&record);
                tokio::time::sleep(Duration::from_secs(2)).await;
                ended.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
    };
    let listening = container(settings(&group), listener);
    listening.start().await.unwrap();
    eventually("the handler runs", || started.all().len() == 1).await;
    listening.stop().await;
    assert_eq!(ended.load(Ordering::SeqCst), 1);
    assert_eq!(started.values(), [0]);
    // The first record is committed, the second one never ran.
    assert_eq!(rest_of(&group, &topic.name).await, [1]);
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_stop_returns_at_shutdown_timeout_and_the_record_comes_again() {
    let topic = Topic::create(1).await;
    publish(&topic.name, 0..1).await;
    let group = unique_topic();
    let seen = Seen::default();
    let mut short = settings(&group);
    short.shutdown_timeout = Duration::from_secs(1);
    let listening = container(short, seen.listener(&topic.name, LIMIT * 10));
    listening.start().await.unwrap();
    eventually("the handler runs", || seen.all().len() == 1).await;
    let stopped = Instant::now();
    listening.stop().await;
    let took = stopped.elapsed();
    assert!(took >= Duration::from_millis(900), "{took:?}");
    assert!(took < Duration::from_secs(2), "{took:?}");
    assert_eq!(rest_of(&group, &topic.name).await, [0]);
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_failed_record_is_not_passed() {
    for panics in [false, true] {
        let topic = Topic::create(1).await;
        publish(&topic.name, 0..4).await;
        let group = unique_topic();
        let seen = Seen::default();
        let listener = {
            let seen = seen.clone();
            Listener::new("Test::on_record", topic.name.as_str(), move |record| {
                let seen = seen.clone();
                async move {
                    seen.add(&record);
                    match record.offset() {
                        2 if panics => panic!("a test panic"),
                        2 => Err(HandlerError::Failed("a test failure".to_owned())),
                        _ => Ok(()),
                    }
                }
            })
        };
        // It waits for its next run until the stop, which does not wait for that.
        let mut waiting = settings(&group);
        waiting.retry_delay = LIMIT * 10;
        let listening = container(waiting, listener);
        listening.start().await.unwrap();
        eventually("the record fails", || seen.values().contains(&2)).await;
        tokio::time::sleep(QUIET).await;
        assert!(!seen.values().contains(&3), "{:?}", seen.values());
        assert!(listening.is_subscribed());
        let stopped = Instant::now();
        listening.stop().await;
        assert!(stopped.elapsed() < Duration::from_secs(5));
        assert_eq!(seen.values(), [0, 1, 2]);
        assert_eq!(rest_of(&group, &topic.name).await, [2, 3]);
        topic.delete().await;
    }
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_full_queue_pauses_and_loses_nothing() {
    const COUNT: i64 = 60;
    let topic = Topic::create(1).await;
    // About ten of them fill the queue of a partition, and the handler is slower than they come.
    let template = KafkaTemplate::new(settings("unused"), TlsMaterial::default());
    for _ in 0..COUNT {
        let body = "x".repeat(100_000);
        template.publish(&topic.name, &body).await.unwrap();
    }
    template.close().await;
    let offsets = Arc::new(Mutex::new(Vec::new()));
    let listener = {
        let offsets = offsets.clone();
        Listener::new("Test::on_record", topic.name.as_str(), move |record| {
            let offsets = offsets.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(40)).await;
                offsets.lock().unwrap().push(record.offset());
                Ok(())
            }
        })
    };
    let container = container(settings(&unique_topic()), listener);
    container.start().await.unwrap();
    eventually("every record has run", || {
        offsets.lock().unwrap().len() >= COUNT as usize
    })
    .await;
    container.stop().await;
    assert_eq!(*offsets.lock().unwrap(), (0..COUNT).collect::<Vec<_>>());
    topic.delete().await;
}

/// The listener `PROXIED` of the test cluster tells its clients to connect to port 59096, where
/// this test runs a proxy to it. Cutting the proxy is a lost cluster for the container alone:
/// the data of the cluster is in tmpfs, which a real restart would empty.
#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_consumption_resumes_after_the_broker_restarts() {
    let topic = Topic::create(2).await;
    let group = unique_topic();
    let mut proxy = Proxy::start().await;
    let seen = Seen::default();
    let listener = seen.listener(&topic.name, Duration::from_millis(1));
    // The interval is also the session timeout, so the outage below ends the membership.
    let mut proxied = settings_on(Proxy::ADDRESS, &group);
    proxied.shutdown_timeout = Duration::from_secs(2);
    let listening =
        container(proxied, listener.concurrency(2)).with_max_poll_interval(Duration::from_secs(6));
    listening.start().await.unwrap();
    publish(&topic.name, 0..10).await;
    eventually("the first records run", || seen.distinct() == 10).await;

    for (round, outage) in [(1, 1), (2, 15)] {
        proxy.cut().await;
        publish(&topic.name, round * 10..round * 10 + 10).await;
        tokio::time::sleep(Duration::from_secs(outage)).await;
        assert_eq!(seen.distinct(), round * 10);
        if outage > 10 {
            assert!(!listening.is_subscribed());
        }
        proxy.resume().await;
        eventually("the records of the outage run", || {
            seen.distinct() == round * 10 + 10
        })
        .await;
    }
    eventually("the group is joined", || listening.is_subscribed()).await;

    // A stop while the cluster is away is bounded.
    proxy.cut().await;
    let stopped = Instant::now();
    listening.stop().await;
    assert!(stopped.elapsed() < Duration::from_secs(3));
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_declare_creates_topic_and_dlq_with_unlimited_retention() {
    let (new, sized) = (
        unique_topic(),
        Topic::create_with(3, &[("max.message.bytes", "5000")]).await,
    );
    let listeners = vec![
        Seen::default().listener(&new, Duration::ZERO),
        Seen::default().listener(&sized.name, Duration::ZERO),
    ];
    let group = settings(&unique_topic());
    let container = ListenerContainer::new(group, TlsMaterial::default(), listeners).unwrap();
    container.declare().await.unwrap();
    // Everything exists now, and nothing changes.
    container.declare().await.unwrap();
    let normal: i64 = topic_config(&new, "max.message.bytes")
        .await
        .parse()
        .unwrap();
    for (topic, bytes) in [(&new, normal), (&sized.name, 5000)] {
        let dead = format!("{topic}.dlq");
        assert_eq!(topic_config(&dead, "retention.ms").await, "-1");
        assert_eq!(topic_config(&dead, "retention.bytes").await, "-1");
        let limit = topic_config(&dead, "max.message.bytes").await;
        assert_eq!(limit, (bytes + 64 * 1024).to_string());
        assert_eq!(support::partitions(&dead), 1);
    }
    assert_ne!(topic_config(&new, "retention.ms").await, "-1");
    assert_eq!(support::partitions(&new), 1);
    // The topic that existed is as it was.
    assert_eq!(support::partitions(&sized.name), 3);
    assert_eq!(topic_config(&sized.name, "max.message.bytes").await, "5000");
    let created = [format!("{new}.dlq"), format!("{}.dlq", sized.name), new];
    delete_topics(&created).await;
    sized.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_a_missing_topic_without_declare_fails_startup() {
    let topic = unique_topic();
    let seen = Seen::default();
    let mut settings = settings(&unique_topic());
    settings.declare = false;
    let missing = container(settings.clone(), seen.listener(&topic, Duration::ZERO));
    assert_eq!(missing.declare().await, Ok(()));
    assert_eq!(missing.start().await, Err(KafkaError::Topic));
    assert!(!missing.is_subscribed());
    missing.stop().await;
    assert!(!topic_exists(&topic));

    // Without `connect-on-startup` the container waits for the topic.
    settings.connect_on_startup = false;
    let waiting = container(settings.clone(), seen.listener(&topic, Duration::ZERO));
    waiting.start().await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!waiting.is_subscribed());
    settings.declare = true;
    let declaring = container(settings, seen.listener(&topic, Duration::ZERO));
    declaring.declare().await.unwrap();
    publish(&topic, 0..1).await;
    eventually("the record runs", || seen.values() == [0]).await;
    waiting.stop().await;
    delete_topics(&[format!("{topic}.dlq"), topic]).await;
}
