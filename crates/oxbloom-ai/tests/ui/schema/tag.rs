use oxbloom_ai::Schema;

#[derive(Schema)]
#[serde(tag = "t")]
struct A {
    a: u8,
}

fn main() {}
