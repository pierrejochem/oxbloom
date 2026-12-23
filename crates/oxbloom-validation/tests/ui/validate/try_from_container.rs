use oxbloom_validation::Validate;
use serde::Deserialize;

#[derive(Deserialize)]
struct Raw {
    name: String,
}

impl From<Raw> for Signup {
    fn from(raw: Raw) -> Signup {
        Signup { name: raw.name }
    }
}

#[derive(Deserialize, Validate)]
#[serde(try_from = "Raw")]
struct Signup {
    #[validate(length(min = 1))]
    name: String,
}

fn main() {}
