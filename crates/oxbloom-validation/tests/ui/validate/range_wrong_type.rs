use oxbloom_validation::Validate;

#[derive(Validate)]
struct Order {
    #[validate(range(max = "ten"))]
    quantity: u8,
}

fn main() {}
