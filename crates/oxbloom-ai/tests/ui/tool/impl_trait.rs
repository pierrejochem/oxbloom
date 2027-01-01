use oxbloom_ai::tool;

/// d
#[tool]
async fn at(city: impl Into<String>) -> Result<(), ()> {
    let _ = city.into();
    Ok(())
}

fn main() {}
