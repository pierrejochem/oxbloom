use serde_json::{Value, json};

/// The JSON schema of what `serde` reads for a type, sent to a model to say what its tool
/// arguments or its reply must look like.
///
/// `#[derive(Schema)]` implements it for a struct with named fields and for an enum with unit
/// variants. Doc comments become the `description`. The `serde` attributes `rename` and
/// `rename_all` are followed, `default`, `alias` and `deny_unknown_fields` are accepted, and any
/// other one is a compile error. An object lists every field as required and allows no other; an
/// `Option` field may be `null`. No schema limits a number or a length.
///
/// # Panics
///
/// `schema()` of types that hold each other panics: a schema cannot describe them here.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::Schema;
///
/// #[derive(Schema)]
/// struct City {
///     name: String,
/// }
///
/// assert_eq!(City::schema()["properties"]["name"]["type"], "string");
/// ```
pub trait Schema {
    /// The schema of the type.
    fn schema() -> Value;
}

macro_rules! schema_of_type {
    ($name:literal: $($ty:ty),*) => {$(
        impl Schema for $ty {
            fn schema() -> Value {
                json!({"type": $name})
            }
        }
    )*};
}

schema_of_type!("boolean": bool);
schema_of_type!("string": String);
schema_of_type!("integer": i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);
schema_of_type!("number": f32, f64);

impl<T: Schema> Schema for Vec<T> {
    fn schema() -> Value {
        json!({"type": "array", "items": T::schema()})
    }
}

impl<T: Schema> Schema for Option<T> {
    fn schema() -> Value {
        json!({"anyOf": [T::schema(), {"type": "null"}]})
    }
}

/// What the code of `#[derive(Schema)]` calls.
pub mod __private {
    use std::cell::Cell;

    use serde_json::{Map, json};

    // What the code of `#[tool]` derives with.
    pub use serde;
    pub use serde_json::Value;

    /// Types nested deeper than this hold each other.
    const MAX_DEPTH: usize = 32;

    thread_local! {
        static DEPTH: Cell<usize> = const { Cell::new(0) };
    }

    /// One level of nested types, left again when dropped.
    pub struct Depth(());

    impl Depth {
        pub fn enter() -> Self {
            let depth = DEPTH.get() + 1;
            assert!(
                depth <= MAX_DEPTH,
                "a recursive type has no schema: types nest deeper than {MAX_DEPTH}"
            );
            DEPTH.set(depth);
            Self(())
        }
    }

    impl Drop for Depth {
        fn drop(&mut self) {
            DEPTH.set(DEPTH.get() - 1);
        }
    }

    pub fn object(properties: Vec<(&str, Value)>) -> Value {
        let required: Vec<&str> = properties.iter().map(|(name, _)| *name).collect();
        let required = json!(required);
        let properties: Map<String, Value> = properties
            .into_iter()
            .map(|(name, schema)| (name.to_owned(), schema))
            .collect();
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        })
    }

    pub fn string_enum(names: &[&str]) -> Value {
        json!({"type": "string", "enum": names})
    }

    pub fn described(mut schema: Value, description: &str) -> Value {
        if let Some(object) = schema.as_object_mut() {
            object.insert("description".to_owned(), description.into());
        }
        schema
    }
}
