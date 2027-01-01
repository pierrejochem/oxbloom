use oxbloom_ai::tools;

struct Clock;

#[tools]
impl Clock {
    #[tool]
    const NOW: u8 = 0;
}

fn main() {}
