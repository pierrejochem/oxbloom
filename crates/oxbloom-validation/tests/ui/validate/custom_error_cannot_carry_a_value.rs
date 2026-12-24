use oxbloom_validation::{CustomError, Validate};

fn not_reserved(value: &str) -> Result<(), CustomError> {
    if value == "admin" {
        return Err(CustomError::new(format!("bad {value}")));
    }
    Ok(())
}

#[derive(Validate)]
struct Signup {
    #[validate(custom = "not_reserved")]
    name: String,
}

fn main() {}
