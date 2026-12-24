use oxbloom_validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct Meta {
    #[validate(length(min = 1))]
    name: String,
}

#[derive(Deserialize, Validate)]
struct Page {
    #[serde(flatten)]
    #[validate(nested, length(min = 1))]
    meta: Meta,
}

fn main() {}
