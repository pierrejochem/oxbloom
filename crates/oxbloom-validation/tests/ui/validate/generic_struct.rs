use oxbloom_validation::Validate;

#[derive(Validate)]
struct Page<T> {
    #[validate(nested)]
    items: Vec<T>,
}

fn main() {}
