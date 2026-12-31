use oxbloom_ai::Schema;

#[derive(Schema)]
struct A {
    #[serde(with = "m")]
    a: u8,
}

fn main() {}
