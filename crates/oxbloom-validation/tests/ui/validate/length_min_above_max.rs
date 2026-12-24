use oxbloom_validation::Validate;

#[derive(Validate)]
struct Signup {
    #[validate(length(min = 5, max = 2))]
    name: String,
}

fn main() {}
