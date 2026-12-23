use oxbloom_validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
#[serde(rename_all(serialize = "camelCase"))]
struct Signup {
    #[validate(length(min = 1))]
    user_name: String,
}

fn main() {}
