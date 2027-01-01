use oxbloom_ai::tool;

struct Clock;

impl Clock {
    /// d
    #[tool]
    async fn now(&self) -> Result<(), ()> {
        Ok(())
    }
}

fn main() {}
