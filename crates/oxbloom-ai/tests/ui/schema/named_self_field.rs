use oxbloom_ai::Schema;

#[derive(Schema)]
struct A {
    a: Option<Box<A>>,
}

fn main() {}
