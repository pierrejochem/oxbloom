use oxbloom_validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct Signup {
    #[serde(rename(serialize = "userName"))]
    #[validate(length(min = 1))]
    user_name: String,
}

fn main() {}
