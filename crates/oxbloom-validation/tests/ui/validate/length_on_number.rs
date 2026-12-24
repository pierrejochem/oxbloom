use oxbloom_validation::Validate;

#[derive(Validate)]
struct Order {
    #[validate(length(max = 3))]
    quantity: u32,
}

fn main() {}
