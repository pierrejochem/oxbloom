use oxbloom_messaging::job_handlers;

struct Mailer;

#[job_handlers]
impl Mailer {
    #[job_handler]
    async fn send(&self, _job: u32) -> Result<(), String> {
        Ok(())
    }
}

fn main() {}
