use oxbloom_validation::Validate;

#[derive(Validate)]
struct Order {
    #[validate(range(min = 10, max = -1))]
    quantity: i32,
}

fn main() {}
