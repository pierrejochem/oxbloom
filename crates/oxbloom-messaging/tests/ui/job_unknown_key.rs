//! A key that does not exist.
use oxbloom_messaging::jobs::Job;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Job)]
#[job(queue = "mail", retries = 3)]
struct SendMail;

fn main() {}
