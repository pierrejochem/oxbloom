use oxbloom_ai::Schema;

#[derive(Schema)]
struct A {
    #[serde(flatten)]
    a: B,
}

#[derive(Schema)]
struct B {
    b: u8,
}

fn main() {}
