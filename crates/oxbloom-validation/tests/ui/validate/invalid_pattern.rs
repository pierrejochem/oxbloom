use oxbloom_validation::Validate;

#[derive(Validate)]
struct Signup {
    #[validate(pattern = "(a")]
    name: String,
}

fn main() {}
