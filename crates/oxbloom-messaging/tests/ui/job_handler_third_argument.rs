use oxbloom_messaging::job_handlers;
use oxbloom_messaging::jobs::Job;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Job)]
#[job(queue = "mail")]
struct SendMail;

struct Mailer;

#[job_handlers]
impl Mailer {
    #[job_handler]
    async fn send(
        &self,
        _job: SendMail,
        _context: oxbloom_messaging::jobs::JobContext,
        _extra: u32,
    ) -> Result<(), String> {
        Ok(())
    }
}

fn main() {}
