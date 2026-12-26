//! The `Job` trait and its derive. The compile errors are in `tests/ui`.
#![cfg(feature = "amqp")]

use oxbloom_messaging::jobs::Job;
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
