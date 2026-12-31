use oxbloom_ai::Schema;

#[derive(Schema)]
struct A {
    #[serde(skip)]
    a: u8,
}

fn main() {}
