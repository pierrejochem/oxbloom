use oxbloom_validation::Validate;

#[derive(Validate)]
struct Signup {
    #[validate(length)]
    name: String,
}

fn main() {}
