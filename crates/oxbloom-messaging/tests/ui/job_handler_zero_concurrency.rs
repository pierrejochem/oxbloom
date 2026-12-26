use oxbloom_messaging::job_handlers;
use oxbloom_messaging::jobs::Job;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Job)]
#[job(queue = "mail")]
struct SendMail;

struct Mailer;

#[job_handlers]
impl Mailer {
    #[job_handler(concurrency = 0)]
    async fn send(&self, _job: SendMail) -> Result<(), String> {
        Ok(())
    }
}

fn main() {}
