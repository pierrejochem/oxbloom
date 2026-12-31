use oxbloom_ai::Schema;

#[derive(Schema)]
struct A {
    a: Vec<Self>,
}

fn main() {}
