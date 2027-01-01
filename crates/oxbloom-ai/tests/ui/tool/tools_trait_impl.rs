use oxbloom_ai::tools;

struct Clock;

trait Now {}

#[tools]
impl Now for Clock {}

fn main() {}
