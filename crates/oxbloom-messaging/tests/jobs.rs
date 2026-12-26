//! The `Job` trait and its derive. The compile errors are in `tests/ui`.
#![cfg(feature = "amqp")]

use std::sync::Arc;
use std::time::Duration;

use oxbloom_config::Config;
use oxbloom_messaging::amqp::{AmqpError, AmqpSettings, RabbitTemplate, TlsMaterial};
use oxbloom_messaging::jobs::{Job, Jobs};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Job)]
#[job(queue = "mail", attempts = 3)]
struct SendMail {
    user_id: u64,
}

#[derive(Serialize, Deserialize, Job)]
#[job(queue = "reports")]
struct Report;

#[derive(Serialize, Deserialize, Job)]
#[job(queue = "batches")]
struct Batch<const SIZE: usize>;

#[test]
fn derive_gives_queue_and_attempts() {
    assert_eq!(SendMail::queue(), "mail");
    assert_eq!(SendMail::attempts(), 3);
    assert_eq!(Report::queue(), "reports");
    assert_eq!(Report::attempts(), 5);
}

#[test]
fn derive_takes_a_generic_type() {
    assert_eq!(Batch::<10>::queue(), "batches");
}

/// A hand-written job, which the checks of the derive do not cover. `KIND` picks its queue.
#[derive(Serialize, Deserialize)]
struct ByHand<const KIND: u8>;

impl<const KIND: u8> Job for ByHand<KIND> {
    fn queue() -> String {
        match KIND {
            0 => String::new(),
            1 => "mail.dlq".to_string(),
            // With `.dlq` it fits in 255 bytes, with `.retry.10000` it does not.
            2 => "x".repeat(250),
            _ => "mail".to_string(),
        }
    }
}

/// `Jobs` for a broker that is not there: a connection attempt is `Connect`, not `Declaration`.
fn jobs(change: impl FnOnce(&mut AmqpSettings)) -> Jobs {
    let config = Config::from_str("[amqp]\nurl = \"amqp://127.0.0.1:1\"").unwrap();
    let mut settings = AmqpSettings::from_config(&config).unwrap();
    change(&mut settings);
    let template = RabbitTemplate::new(settings.clone(), TlsMaterial::default());
    Jobs::new(Arc::new(template), settings, TlsMaterial::default())
}

#[tokio::test]
async fn enqueue_refuses_a_name_that_is_too_long() {
    for declare in [true, false] {
        let jobs = jobs(|settings| settings.declare = declare);
        let result = jobs.enqueue(&ByHand::<2>).await;
        assert_eq!(result, Err(AmqpError::Declaration), "declare = {declare}");
    }
}

#[tokio::test]
async fn enqueue_refuses_an_empty_queue_and_a_dead_letter_queue() {
    let jobs = jobs(|_| {});
    assert_eq!(
        jobs.enqueue(&ByHand::<0>).await,
        Err(AmqpError::Declaration)
    );
    assert_eq!(
        jobs.enqueue(&ByHand::<1>).await,
        Err(AmqpError::Declaration)
    );
}

#[tokio::test]
async fn enqueue_refuses_a_delay_that_no_wait_queue_can_have() {
    for delay in [Duration::ZERO, Duration::from_millis(1 << 32)] {
        let jobs = jobs(|settings| settings.retry_delays = vec![delay]);
        let result = jobs.enqueue(&ByHand::<3>).await;
        assert_eq!(result, Err(AmqpError::Declaration), "{delay:?}");
    }
}

#[tokio::test]
async fn enqueue_without_retry_delays_goes_on_to_the_broker() {
    let jobs = jobs(|settings| settings.retry_delays = Vec::new());
    assert_eq!(jobs.enqueue(&ByHand::<3>).await, Err(AmqpError::Connect));
}
