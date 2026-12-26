//! The dead-letter queue of another queue.
use oxbloom_messaging::jobs::Job;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Job)]
#[job(queue = "mail.dlq")]
struct SendMail;

fn main() {}
