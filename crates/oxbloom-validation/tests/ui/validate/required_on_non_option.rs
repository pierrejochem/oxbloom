use oxbloom_validation::Validate;

#[derive(Validate)]
struct Signup {
    #[validate(required)]
    name: String,
}

fn main() {}
