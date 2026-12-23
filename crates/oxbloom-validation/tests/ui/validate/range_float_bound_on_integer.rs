use oxbloom_validation::Validate;

#[derive(Validate)]
struct Order {
    #[validate(range(min = 1.5))]
    quantity: u32,
}

fn main() {}
