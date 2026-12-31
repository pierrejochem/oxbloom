use oxbloom_ai::Schema;

#[derive(Schema)]
struct A {
    a: u8,
    #[serde(rename = "a")]
    b: u8,
}

fn main() {}
