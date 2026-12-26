//! Jobs against a real broker (`OXBLOOM_TEST_AMQP_URL`, see `make test-db`).
#![cfg(feature = "amqp")]

mod support;

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use lapin::types::{AMQPValue, FieldTable};
use oxbloom_config::Config;
use oxbloom_messaging::amqp::{AmqpError, AmqpSettings, RabbitTemplate, TlsMaterial};
use oxbloom_messaging::jobs::{Job, Jobs};
use serde::{Deserialize, Serialize};
use support::{Broker, broker_url, eventually, unique_queue};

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
