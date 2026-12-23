use oxbloom_validation::Validate;

#[derive(Validate)]
struct Order {
    #[validate(range())]
    quantity: u32,
}

fn main() {}
