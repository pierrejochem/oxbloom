use oxbloom_validation::Validate;

#[derive(Validate)]
struct Signup {
    #[validate(email, length(max = 100))]
    #[validate(email)]
    email: String,
}

fn main() {}
