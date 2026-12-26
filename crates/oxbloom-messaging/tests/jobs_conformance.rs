//! Jobs against a real broker (`OXBLOOM_TEST_AMQP_URL`, see `make test-db`).
#![cfg(feature = "amqp")]

mod support;

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use lapin::types::{AMQPValue, FieldTable};
use oxbloom_config::Config;
use oxbloom_messaging::amqp::{
    AmqpError, AmqpSettings, HandlerError, Listener, ListenerContainer, RabbitTemplate, TlsMaterial,
};
use oxbloom_messaging::jobs::{Job, JobContext, Jobs};
use serde::{Deserialize, Serialize};
use support::{Broker, Proxy, broker_url, eventually, unique_queue};
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

/// A job with a queue of its own in every run. Each test takes its own `TEST`.
#[derive(Serialize, Deserialize)]
struct Mail<const TEST: u8> {
    user_id: u64,
}

impl<const TEST: u8> Job for Mail<TEST> {
    fn queue() -> String {
        static QUEUES: [OnceLock<String>; 3] = [const { OnceLock::new() }; 3];
        QUEUES[usize::from(TEST)].get_or_init(unique_queue).clone()
    }
}

fn jobs(declare: bool) -> Jobs {
    let config = Config::from_str(&format!(
        "[amqp]\nurl = \"{}\"\ndeclare = {declare}\n\
         [amqp.jobs]\nretry-delays = [\"100ms\", \"1h\", \"100ms\"]",
        broker_url()
    ))
    .unwrap();
    let settings = AmqpSettings::from_config(&config).unwrap();
    let template = RabbitTemplate::new(settings.clone(), TlsMaterial::default());
    Jobs::new(Arc::new(template), settings, TlsMaterial::default())
}

/// Lets `broker` delete everything that `jobs` declares for `queue`.
fn delete_later(broker: &Broker, queue: &str) {
    for end in ["", ".dlq", ".retry.100", ".retry.3600000"] {
        broker.delete_later(&format!("{queue}{end}"));
    }
}

async fn holds(broker: &Broker, queue: &str, messages: u32) {
    eventually(async || match broker.message_count(queue).await {
        count if count == messages => Ok(()),
        count => Err(count),
    })
    .await;
}

fn wait_arguments(queue: &str, ttl: i64) -> FieldTable {
    let text = |value: &str| AMQPValue::LongString(value.into());
    let mut arguments = FieldTable::default();
    for (name, value) in [
        ("x-queue-type", text("quorum")),
        ("x-message-ttl", AMQPValue::LongLongInt(ttl)),
        ("x-dead-letter-exchange", text("")),
        ("x-dead-letter-routing-key", text(queue)),
        ("x-dead-letter-strategy", text("at-least-once")),
        ("x-overflow", text("reject-publish")),
    ] {
        arguments.insert(name.into(), value);
    }
    arguments
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_enqueue_declares_and_publishes() {
    let broker = Broker::connect().await;
    let queue = Mail::<0>::queue();
    delete_later(&broker, &queue);
    let jobs = jobs(true);
    jobs.enqueue(&Mail::<0> { user_id: 7 }).await.unwrap();

    holds(&broker, &queue, 1).await;
    holds(&broker, &format!("{queue}.dlq"), 0).await;
    for (wait, ttl) in [("retry.100", 100), ("retry.3600000", 3_600_000)] {
        let wait = format!("{queue}.{wait}");
        holds(&broker, &wait, 0).await;
        broker
            .assert_arguments(&wait, wait_arguments(&queue, ttl))
            .await;
    }
    let message = broker.get(&queue).await.expect("no message");
    assert_eq!(message.delivery.data, br#"{"user_id":7}"#);

    // What waits on a wait queue comes back to the job's queue.
    let wait = format!("{queue}.retry.100");
    broker.publish(&wait, b"again", FieldTable::default()).await;
    holds(&broker, &queue, 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    holds(&broker, &wait, 0).await;
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_enqueue_declares_again_after_delete() {
    let broker = Broker::connect().await;
    let queue = Mail::<1>::queue();
    delete_later(&broker, &queue);
    let jobs = jobs(true);
    let job = Mail::<1> { user_id: 1 };
    jobs.enqueue(&job).await.unwrap();

    broker.delete(&queue).await;
    // Not declared before each publish: the deletion shows once.
    assert_eq!(jobs.enqueue(&job).await, Err(AmqpError::Unroutable));
    assert_eq!(jobs.enqueue(&job).await, Ok(()));
    holds(&broker, &queue, 1).await;
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_enqueue_declares_nothing_without_declare() {
    let result = jobs(false).enqueue(&Mail::<2> { user_id: 1 }).await;
    assert_eq!(result, Err(AmqpError::Unroutable));
}

/// A job that is retried, with a queue of its own in every run. Each test takes its own `TEST`.
#[derive(Serialize, Deserialize)]
struct Work<const TEST: u8, const ATTEMPTS: u32> {
    number: u32,
}

impl<const TEST: u8, const ATTEMPTS: u32> Job for Work<TEST, ATTEMPTS> {
    fn queue() -> String {
        static QUEUES: [OnceLock<String>; 12] = [const { OnceLock::new() }; 12];
        QUEUES[usize::from(TEST)].get_or_init(unique_queue).clone()
    }

    fn attempts() -> u32 {
        ATTEMPTS
    }
}

const JOB: &[u8] = br#"{"number":7}"#;

fn retry_settings(url: &str, declare: bool) -> AmqpSettings {
    let config = Config::from_str(&format!(
        "[amqp]\nurl = \"{url}\"\ndeclare = {declare}\nshutdown-timeout = \"3s\"\n\
         [amqp.jobs]\nretry-delays = [\"100ms\", \"200ms\"]"
    ))
    .unwrap();
    AmqpSettings::from_config(&config).unwrap()
}

/// A container whose handler reports the attempt of every run and then answers with `result`.
fn worker<J: Job>(
    settings: AmqpSettings,
    result: impl Fn(JobContext) -> Result<(), HandlerError> + Send + Sync + 'static,
) -> (ListenerContainer, UnboundedReceiver<u32>) {
    let (sender, receiver) = unbounded_channel();
    let result = Arc::new(result);
    let listener = Listener::job("worker", move |_: J, context: JobContext| {
        let (sender, result) = (sender.clone(), result.clone());
        async move {
            let _ = sender.send(context.attempt());
            assert_eq!(context.attempts(), J::attempts());
            result(context)
        }
    });
    let container =
        ListenerContainer::new(settings, TlsMaterial::default(), vec![listener]).unwrap();
    (container, receiver)
}

fn failure() -> Result<(), HandlerError> {
    Err(HandlerError::Failed("still broken".to_owned()))
}

async fn next(attempts: &mut UnboundedReceiver<u32>) -> u32 {
    tokio::time::timeout(Duration::from_secs(10), attempts.recv())
        .await
        .expect("no run")
        .unwrap()
}

/// The queue of `J`; `cleanup` deletes it with its other queues.
fn retry_queue<J: Job>(broker: &Broker) -> String {
    let queue = J::queue();
    for end in ["", ".dlq", ".retry.100", ".retry.200"] {
        broker.delete_later(&format!("{queue}{end}"));
    }
    queue
}

/// Checks after a stop what is left; an unacknowledged message is back by then.
async fn assert_left(broker: &Broker, queue: &str, ready: u32, dead: u32) {
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(broker.message_count(queue).await, ready, "ready");
    let dead_letters = format!("{queue}.dlq");
    assert_eq!(broker.message_count(&dead_letters).await, dead, "dead");
    for wait in [".retry.100", ".retry.200"] {
        let wait = format!("{queue}{wait}");
        assert_eq!(broker.message_count(&wait).await, 0, "{wait}");
    }
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_job_succeeds_on_a_later_attempt() {
    type Task = Work<0, 5>;
    let broker = Broker::connect().await;
    let queue = retry_queue::<Task>(&broker);
    let settings = retry_settings(&broker_url(), true);
    let (container, mut attempts) = worker::<Task>(settings, |context| match context.attempt() {
        1 | 2 => failure(),
        _ => Ok(()),
    });
    container.start().await.unwrap();
    let started = Instant::now();
    broker.publish(&queue, JOB, FieldTable::default()).await;
    for attempt in 1..=3 {
        assert_eq!(next(&mut attempts).await, attempt);
    }
    // It waited 100 ms and 200 ms.
    assert!(started.elapsed() >= Duration::from_millis(300));
    container.stop().await;
    assert_left(&broker, &queue, 0, 0).await;
    assert!(attempts.try_recv().is_err());
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_job_is_dead_lettered_after_the_last_attempt() {
    type Task = Work<1, 3>;
    let broker = Broker::connect().await;
    let queue = retry_queue::<Task>(&broker);
    let settings = retry_settings(&broker_url(), true);
    let (container, mut attempts) = worker::<Task>(settings, |_| failure());
    container.start().await.unwrap();
    broker.publish(&queue, JOB, FieldTable::default()).await;
    for attempt in 1..=3 {
        assert_eq!(next(&mut attempts).await, attempt);
    }
    let dead_letters = format!("{queue}.dlq");
    holds(&broker, &dead_letters, 1).await;
    assert_left(&broker, &queue, 0, 1).await;
    assert!(attempts.try_recv().is_err(), "a run after the last one");
    let dead = broker.get(&dead_letters).await.unwrap();
    assert_eq!(dead.delivery.data, JOB);

    // An attempt above the maximum is the last one as well.
    let mut headers = FieldTable::default();
    headers.insert("x-oxbloom-attempt".into(), AMQPValue::LongInt(9));
    broker.publish(&queue, JOB, headers).await;
    assert_eq!(next(&mut attempts).await, 9);
    holds(&broker, &dead_letters, 1).await;
    container.stop().await;
    assert_left(&broker, &queue, 0, 1).await;
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_panicking_job_is_retried() {
    type Task = Work<2, 5>;
    let broker = Broker::connect().await;
    let queue = retry_queue::<Task>(&broker);
    let settings = retry_settings(&broker_url(), true);
    let (container, mut attempts) = worker::<Task>(settings, |context| {
        assert!(context.attempt() > 1, "a test panic");
        Ok(())
    });
    container.start().await.unwrap();
    broker.publish(&queue, JOB, FieldTable::default()).await;
    assert_eq!(next(&mut attempts).await, 1);
    assert_eq!(next(&mut attempts).await, 2);
    container.stop().await;
    assert_left(&broker, &queue, 0, 0).await;
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_undecodable_job_goes_to_the_dead_letter_queue() {
    type Task = Work<3, 5>;
    let broker = Broker::connect().await;
    let queue = retry_queue::<Task>(&broker);
    let settings = retry_settings(&broker_url(), true);
    let (container, mut attempts) = worker::<Task>(settings.clone(), |_| Ok(()));
    container.start().await.unwrap();
    let template = RabbitTemplate::new(settings, TlsMaterial::default());
    template.publish(&queue, "not a job").await.unwrap();
    holds(&broker, &format!("{queue}.dlq"), 1).await;
    container.stop().await;
    assert_left(&broker, &queue, 0, 1).await;
    assert!(attempts.try_recv().is_err(), "the handler ran");
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_job_survives_a_restart_while_waiting() {
    type Task = Work<4, 5>;
    let broker = Broker::connect().await;
    let queue = retry_queue::<Task>(&broker);
    let settings = retry_settings(&broker_url(), true);
    let (first, mut attempts) = worker::<Task>(settings.clone(), |_| failure());
    first.start().await.unwrap();
    broker.publish(&queue, JOB, FieldTable::default()).await;
    assert_eq!(next(&mut attempts).await, 1);
    // It lets the failed run hand its job over, and takes no new one.
    first.stop().await;
    assert!(attempts.try_recv().is_err());

    let (second, mut attempts) = worker::<Task>(settings, |_| Ok(()));
    second.start().await.unwrap();
    assert_eq!(next(&mut attempts).await, 2);
    second.stop().await;
    assert_left(&broker, &queue, 0, 0).await;
    broker.cleanup().await;
}

/// The queue of `J` without its wait queues, as an operator who forgot them makes it.
async fn queue_without_waits<J: Job>(broker: &Broker) -> String {
    let queue = retry_queue::<J>(broker);
    let mut arguments = FieldTable::default();
    arguments.insert(
        "x-queue-type".into(),
        AMQPValue::LongString("quorum".into()),
    );
    broker.declare(&queue, arguments).await;
    queue
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_failed_retry_publish_does_not_rerun_the_handler() {
    type Task = Work<5, 5>;
    let broker = Broker::connect().await;
    let queue = queue_without_waits::<Task>(&broker).await;
    let settings = retry_settings(&broker_url(), false);
    let (container, mut attempts) = worker::<Task>(settings, |context| match context.attempt() {
        1 => failure(),
        _ => Ok(()),
    });
    container.start().await.unwrap();
    broker.publish(&queue, JOB, FieldTable::default()).await;
    assert_eq!(next(&mut attempts).await, 1);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(attempts.try_recv().is_err(), "the handler ran again");
    let wait = format!("{queue}.retry.100");
    broker.declare(&wait, wait_arguments(&queue, 100)).await;
    assert_eq!(next(&mut attempts).await, 2);
    container.stop().await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(broker.message_count(&queue).await, 0);
    assert_eq!(broker.message_count(&wait).await, 0);
    assert!(attempts.try_recv().is_err());
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_stop_with_a_held_retry_returns() {
    type Task = Work<6, 5>;
    let broker = Broker::connect().await;
    let queue = queue_without_waits::<Task>(&broker).await;
    let settings = retry_settings(&broker_url(), false);
    let limit = settings.shutdown_timeout;
    let (container, mut attempts) = worker::<Task>(settings, |_| failure());
    container.start().await.unwrap();
    broker.publish(&queue, JOB, FieldTable::default()).await;
    assert_eq!(next(&mut attempts).await, 1);
    // Into the pauses between the publishes.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(broker.message_count(&queue).await, 0, "not held");
    let stopping = Instant::now();
    container.stop().await;
    let took = stopping.elapsed();
    assert!(took < limit, "{took:?}");
    holds(&broker, &queue, 1).await;
    let message = broker.get(&queue).await.unwrap().delivery;
    assert_eq!(message.data, JOB);
    assert!(message.redelivered, "a new message");
    assert!(attempts.try_recv().is_err());
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_lost_connection_ends_a_held_retry() {
    type Task = Work<7, 5>;
    let broker = Broker::connect().await;
    let queue = queue_without_waits::<Task>(&broker).await;
    let proxy = Proxy::start().await;
    let settings = retry_settings(&proxy.url, false);
    let (container, mut attempts) = worker::<Task>(settings, |context| match context.attempt() {
        1 => failure(),
        _ => Ok(()),
    });
    container.start().await.unwrap();
    broker.publish(&queue, JOB, FieldTable::default()).await;
    assert_eq!(next(&mut attempts).await, 1);
    tokio::time::sleep(Duration::from_millis(500)).await;
    proxy.cut();
    // The broker gives the job out again, so the held one must free the only slot, and must
    // not be published as well.
    assert_eq!(next(&mut attempts).await, 1);
    let wait = format!("{queue}.retry.100");
    broker.declare(&wait, wait_arguments(&queue, 100)).await;
    assert_eq!(next(&mut attempts).await, 2);
    // Longer than the pause that the first held publish would be in.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(attempts.try_recv().is_err(), "the job was doubled");
    container.stop().await;
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_retried_job_is_not_dropped_as_a_cycle() {
    type Task = Work<8, 6>;
    let broker = Broker::connect().await;
    let queue = retry_queue::<Task>(&broker);
    let settings = retry_settings(&broker_url(), true);
    let (container, mut attempts) = worker::<Task>(settings, |_| failure());
    container.start().await.unwrap();
    broker.publish(&queue, JOB, FieldTable::default()).await;
    for attempt in 1..=6 {
        assert_eq!(next(&mut attempts).await, attempt);
    }
    holds(&broker, &format!("{queue}.dlq"), 1).await;
    container.stop().await;
    assert_left(&broker, &queue, 0, 1).await;
    assert!(attempts.try_recv().is_err());
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_stop_is_bounded_when_a_retry_publish_hangs() {
    type Task = Work<9, 5>;
    let broker = Broker::connect().await;
    let queue = retry_queue::<Task>(&broker);
    let proxy = Proxy::start().await;
    let (sender, mut attempts) = unbounded_channel();
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let listener = Listener::job("hanging", move |_: Task, context: JobContext| {
        let (sender, gate) = (sender.clone(), gate.clone());
        async move {
            let _ = sender.send(context.attempt());
            gate.notified().await;
            failure()
        }
    });
    let mut settings = retry_settings(&proxy.url, true);
    settings.shutdown_timeout = Duration::from_millis(500);
    let container =
        ListenerContainer::new(settings, TlsMaterial::default(), vec![listener]).unwrap();
    container.start().await.unwrap();
    broker.publish(&queue, JOB, FieldTable::default()).await;
    assert_eq!(next(&mut attempts).await, 1);
    // The publish then gets no answer, which `publish-timeout` allows for five seconds.
    proxy.stall(true);
    release.notify_one();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let stopping = Instant::now();
    container.stop().await;
    assert!(stopping.elapsed() < Duration::from_secs(1));
    proxy.cut();
    holds(&broker, &queue, 1).await;
    assert_left(&broker, &queue, 1, 0).await;
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_retry_connects_when_that_takes_longer_than_a_publish() {
    type Task = Work<10, 5>;
    let broker = Broker::connect().await;
    let queue = retry_queue::<Task>(&broker);
    let proxy = Proxy::start_slow(Duration::from_millis(800)).await;
    let mut settings = retry_settings(&proxy.url, true);
    settings.publish_timeout = Duration::from_millis(400);
    let (container, mut attempts) = worker::<Task>(settings, |context| match context.attempt() {
        1 => failure(),
        _ => Ok(()),
    });
    container.start().await.unwrap();
    broker.publish(&queue, JOB, FieldTable::default()).await;
    assert_eq!(next(&mut attempts).await, 1);
    assert_eq!(next(&mut attempts).await, 2);
    container.stop().await;
    assert_left(&broker, &queue, 0, 0).await;
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_retried_job_carries_only_the_attempt_header() {
    type Task = Work<11, 5>;
    let broker = Broker::connect().await;
    let queue = queue_without_waits::<Task>(&broker).await;
    // Without a TTL the retried message stays there.
    let wait = format!("{queue}.retry.100");
    broker.declare(&wait, FieldTable::default()).await;
    let settings = retry_settings(&broker_url(), false);
    let (container, mut attempts) = worker::<Task>(settings, |_| failure());
    container.start().await.unwrap();
    let mut headers = FieldTable::default();
    headers.insert("tenant".into(), AMQPValue::LongString("acme".into()));
    broker.publish(&queue, JOB, headers).await;
    assert_eq!(next(&mut attempts).await, 1);
    holds(&broker, &wait, 1).await;
    let retried = broker.get(&wait).await.unwrap().delivery;
    assert_eq!(retried.data, JOB);
    let mut expected = FieldTable::default();
    expected.insert("x-oxbloom-attempt".into(), AMQPValue::LongLongInt(2));
    assert_eq!(retried.properties.headers(), &Some(expected));
    container.stop().await;
    broker.cleanup().await;
}
