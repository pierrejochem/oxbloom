use oxbloom_ai::tool;

/// d
#[tool]
async fn at((a, b): (u8, u8)) -> Result<(), ()> {
    let _ = (a, b);
    Ok(())
}

fn main() {}
