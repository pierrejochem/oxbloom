//! The meters of jobs, against a real broker (`OXBLOOM_TEST_AMQP_URL`, see `make test-db`).
#![cfg(feature = "metrics")]

mod support;

use std::sync::{Arc, OnceLock};

use lapin::types::FieldTable;
use oxbloom_config::Config;
use oxbloom_messaging::amqp::{
    AmqpSettings, HandlerError, Listener, ListenerContainer, TlsMaterial,
};
use oxbloom_messaging::jobs::Job;
use oxbloom_observability::{MeterRegistry, Tags};
use serde::{Deserialize, Serialize};
use support::{Broker, broker_url, eventually, unique_queue};

/// The text of every body, which no tag may hold.
const BODY: &str = "body-value";

#[derive(Serialize, Deserialize)]
struct Task {
    fail: bool,
    text: String,
}

impl Job for Task {
    fn queue() -> String {
        static QUEUE: OnceLock<String> = OnceLock::new();
        QUEUE.get_or_init(unique_queue).clone()
    }

    fn attempts() -> u32 {
        2
    }
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_job_metrics() {
    let broker = Broker::connect().await;
    let queue = Task::queue();
    for end in ["", ".dlq", ".retry.100"] {
        broker.delete_later(&format!("{queue}{end}"));
    }
    let plain = broker.listener_queue();
    let config = Config::from_str(&format!(
        "[amqp]\nurl = \"{}\"\n[amqp.jobs]\nretry-delays = [\"100ms\"]",
        broker_url()
    ))
    .unwrap();
    let settings = AmqpSettings::from_config(&config).unwrap();
    let registry = Arc::new(MeterRegistry::default());
    let job = Listener::job("tasks", |task: Task, _context| async move {
        if task.fail {
            Err(HandlerError::Failed("failed".into()))
        } else {
            Ok(())
        }
    });
    let other = Listener::new("plain", &plain, |_| async { Ok(()) });
    let container = ListenerContainer::new(settings, TlsMaterial::default(), vec![job, other])
        .unwrap()
        .with_meters(registry.clone());
    container.start().await.unwrap();

    broker.publish(&plain, b"1", FieldTable::default()).await;
    for body in [
        format!(r#"{{"fail":false,"text":"{BODY}"}}"#),
        // Runs twice: one retry, then dead.
        format!(r#"{{"fail":true,"text":"{BODY}"}}"#),
        format!(r#""{BODY}""#),
    ] {
        broker
            .publish(&queue, body.as_bytes(), FieldTable::default())
            .await;
    }

    let count = |outcome: &str| {
        let tags = Tags::of([("queue", queue.as_str()), ("outcome", outcome)]);
        registry.counter("oxbloom.jobs", tags).unwrap().count()
    };
    let outcomes = ["success", "retry", "dead", "invalid"];
    eventually(async || match outcomes.map(count) {
        [1, 1, 1, 1] => Ok(()),
        counts => Err(format!("{counts:?}")),
    })
    .await;
    container.stop().await;
    assert_eq!(outcomes.map(count), [1, 1, 1, 1]);
    assert_eq!(broker.message_count(&plain).await, 0);

    // The undecodable body ran nothing.
    let tags = Tags::of([("queue", queue.as_str())]);
    let timer = registry.timer("oxbloom.jobs.duration", tags).unwrap();
    assert_eq!(timer.count(), 3);
    // The plain listener recorded nothing.
    assert_eq!(registry.series_count("oxbloom.jobs"), 4);
    assert_eq!(registry.series_count("oxbloom.jobs.duration"), 1);
    for name in ["oxbloom.jobs", "oxbloom.jobs.duration"] {
        let view = registry.describe(name, &[]).unwrap();
        for (key, values) in view.available_tags {
            assert!(["queue", "outcome"].contains(&key.as_str()), "{key}");
            assert!(
                values.iter().all(|value| !value.contains(BODY)),
                "{values:?}"
            );
        }
    }
    broker.cleanup().await;
}
