//! The `Job` trait and its derive, `Jobs` and `#[job_handlers]`. The compile errors are
//! in `tests/ui`.
#![cfg(feature = "amqp")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use oxbloom_config::Config;
use oxbloom_messaging::__private::call;
use oxbloom_messaging::amqp::{
    AmqpError, AmqpListeners, AmqpSettings, Delivery, HandlerError, Listener, ListenerContainer,
    RabbitTemplate, TlsMaterial,
};
use oxbloom_messaging::job_handlers;
use oxbloom_messaging::jobs::{Job, JobContext, Jobs};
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

/// Settings for a broker that is not there: a connection attempt is `Connect`, not
/// `Declaration`.
fn settings(change: impl FnOnce(&mut AmqpSettings)) -> AmqpSettings {
    let config = Config::from_str("[amqp]\nurl = \"amqp://127.0.0.1:1\"").unwrap();
    let mut settings = AmqpSettings::from_config(&config).unwrap();
    change(&mut settings);
    settings
}

fn jobs(change: impl FnOnce(&mut AmqpSettings)) -> Jobs {
    let settings = settings(change);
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

fn container<J: Job>(change: impl FnOnce(&mut AmqpSettings)) -> Result<(), AmqpError> {
    let listener = Listener::job("a job", |_: J, _| async { Ok(()) });
    ListenerContainer::new(settings(change), TlsMaterial::default(), vec![listener]).map(|_| ())
}

#[test]
fn a_container_refuses_a_job_with_an_unusable_queue_name() {
    for declare in [true, false] {
        let refused = [
            container::<ByHand<0>>(|settings| settings.declare = declare),
            container::<ByHand<1>>(|settings| settings.declare = declare),
            container::<ByHand<2>>(|settings| settings.declare = declare),
        ];
        assert_eq!(
            refused,
            [Err(AmqpError::Declaration); 3],
            "declare = {declare}"
        );
        let accepted = container::<ByHand<3>>(|settings| settings.declare = declare);
        assert_eq!(accepted, Ok(()), "declare = {declare}");
    }
}

/// A job that runs once: `attempts` 0 counts as 1.
#[derive(Serialize, Deserialize)]
struct Once {
    number: u32,
}

impl Job for Once {
    fn queue() -> String {
        "once".to_string()
    }

    fn attempts() -> u32 {
        0
    }
}

#[test]
fn a_container_refuses_retries_without_delays() {
    // A retry would have no queue to wait on. A job that never retries needs none.
    let result = container::<ByHand<3>>(|settings| settings.retry_delays = Vec::new());
    assert_eq!(result, Err(AmqpError::Declaration));
    let result = container::<Once>(|settings| settings.retry_delays = Vec::new());
    assert_eq!(result, Ok(()));
}

#[test]
fn a_job_binding_is_checked() {
    let listener = Listener::job("a job", |_: SendMail, _| async { Ok(()) }).binding("", "key");
    let result = ListenerContainer::new(settings(|_| {}), TlsMaterial::default(), vec![listener]);
    assert_eq!(result.unwrap_err(), AmqpError::Declaration);
}

#[tokio::test]
async fn a_job_handler_gets_the_job_and_its_context() {
    let listener = Listener::job("once", |job: Once, context: JobContext| async move {
        let seen = (job.number, context.attempt(), context.attempts());
        Err(HandlerError::Failed(format!("{seen:?}")))
    });
    assert_eq!(listener.queue(), "once");
    let result = call(&listener, Delivery::new(br#"{"number":7}"#.to_vec())).await;
    assert_eq!(result, Err(HandlerError::Failed("(7, 1, 1)".to_owned())));
    let result = call(&listener, Delivery::new(b"seven".to_vec())).await;
    assert_eq!(result, Err(HandlerError::Decode));
}

#[derive(Default)]
struct Worker {
    seen: Mutex<Vec<String>>,
}

#[job_handlers]
impl Worker {
    #[job_handler]
    async fn send(&self, job: SendMail) -> Result<(), String> {
        self.seen
            .lock()
            .unwrap()
            .push(format!("mail {}", job.user_id));
        Ok(())
    }

    #[oxbloom_messaging::job_handler(concurrency = 4)]
    async fn run_once(&self, job: Once, context: JobContext) -> Result<(), String> {
        let seen = (job.number, context.attempt(), context.attempts());
        Err(format!("{seen:?}"))
    }

    #[cfg(any())]
    #[job_handler]
    async fn absent(&self, _: Report) -> Result<(), String> {
        Ok(())
    }

    #[allow(dead_code)]
    fn not_a_handler(&self) {}
}

#[tokio::test]
async fn handlers_give_one_listener_per_method() {
    let worker = Arc::new(Worker::default());
    let listeners = worker.clone().amqp_listeners();
    let queues: Vec<&str> = listeners.iter().map(Listener::queue).collect();
    assert_eq!(queues, ["mail", "once"]);
    let shown: Vec<String> = listeners.iter().map(|l| format!("{l:?}")).collect();
    assert!(shown[0].contains(r#"name: "Worker::send""#));
    assert!(shown[0].contains("concurrency: 1,"));
    assert!(shown[1].contains(r#"name: "Worker::run_once""#));
    assert!(shown[1].contains("concurrency: 4,"));

    let delivery = Delivery::new(br#"{"user_id":7}"#.to_vec());
    assert_eq!(call(&listeners[0], delivery).await, Ok(()));
    let delivery = Delivery::new(b"seven".to_vec());
    let result = call(&listeners[0], delivery).await;
    assert_eq!(result, Err(HandlerError::Decode));
    assert_eq!(*worker.seen.lock().unwrap(), ["mail 7"]);
}

#[tokio::test]
async fn context_is_passed() {
    let listeners = Arc::new(Worker::default()).amqp_listeners();
    let delivery = Delivery::new(br#"{"number":7}"#.to_vec());
    let result = call(&listeners[1], delivery).await;
    assert_eq!(result, Err(HandlerError::Failed("(7, 1, 1)".to_owned())));
}
