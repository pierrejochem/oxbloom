//! A key given twice, in two attributes.
use oxbloom_messaging::jobs::Job;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Job)]
#[job(queue = "mail")]
#[job(queue = "post")]
struct SendMail;

fn main() {}
