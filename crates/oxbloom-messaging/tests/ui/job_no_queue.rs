//! A job without a queue.
use oxbloom_messaging::jobs::Job;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Job)]
#[job(attempts = 3)]
struct SendMail;

fn main() {}
