use oxbloom_validation::Validate;

#[derive(Validate)]
enum Shape {
    Circle { radius: f64 },
}

fn main() {}
