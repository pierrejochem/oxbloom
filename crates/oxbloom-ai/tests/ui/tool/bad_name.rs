use oxbloom_ai::tool;

#[tool(name = "the time", description = "d")]
async fn now() -> Result<(), ()> {
    Ok(())
}

fn main() {}
