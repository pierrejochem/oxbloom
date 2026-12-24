use oxbloom_validation::Validate;

#[derive(Validate)]
struct Signup {
    #[validate(pattern = "a)|(b")]
    name: String,
}

fn main() {}
