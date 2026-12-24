use oxbloom_validation::Validate;

// Only `Validate` is derived: serde refuses `rename_all_fields` on a struct by itself.
#[derive(Validate)]
#[serde(rename_all_fields = "camelCase")]
struct Signup {
    #[validate(length(min = 1))]
    user_name: String,
}

fn main() {}
