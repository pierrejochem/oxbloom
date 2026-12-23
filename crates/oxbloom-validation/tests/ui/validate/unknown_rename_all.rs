use oxbloom_validation::Validate;

// Only `Validate` is derived: serde refuses an unknown convention by itself.
#[derive(Validate)]
#[serde(rename_all = "camel_case")]
struct Signup {
    #[validate(length(min = 1))]
    user_name: String,
}

fn main() {}
