//! A job that never runs.
use oxbloom_messaging::jobs::Job;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Job)]
#[job(queue = "mail", attempts = 0)]
struct SendMail;

fn main() {}
