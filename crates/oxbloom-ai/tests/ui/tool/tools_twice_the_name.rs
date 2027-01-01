use oxbloom_ai::tools;

struct Clock;

#[tools]
impl Clock {
    /// d
    #[tool]
    async fn now(&self) -> Result<(), ()> {
        Ok(())
    }

    /// d
    #[tool(name = "now")]
    async fn later(&self) -> Result<(), ()> {
        Ok(())
    }
}

fn main() {}
