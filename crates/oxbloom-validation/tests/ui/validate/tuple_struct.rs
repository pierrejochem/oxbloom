use oxbloom_validation::Validate;

#[derive(Validate)]
struct Name(#[validate(length(min = 1))] String);

fn main() {}
