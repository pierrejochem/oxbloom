use oxbloom_validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct Signup {
    #[serde(skip_deserializing)]
    #[validate(length(min = 1))]
    name: String,
}

fn main() {}
