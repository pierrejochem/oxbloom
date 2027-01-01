use oxbloom_ai::tools;

struct Clock;

#[tools]
impl Clock {
    /// d
    #[tool]
    async fn now() -> Result<(), ()> {
        Ok(())
    }
}

fn main() {}
