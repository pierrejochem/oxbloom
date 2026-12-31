use oxbloom_ai::Schema;

#[derive(Schema)]
struct A {
    #[serde(rename(serialize = "b"))]
    a: u8,
}

fn main() {}
