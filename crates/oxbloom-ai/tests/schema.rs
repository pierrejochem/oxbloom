//! `Schema` and its derive.

use oxbloom_ai::Schema;
use serde::Serialize;
use serde_json::{Value, json};

#[test]
fn primitives() {
    assert_eq!(bool::schema(), json!({"type": "boolean"}));
    assert_eq!(String::schema(), json!({"type": "string"}));
    for integer in [u8::schema(), i64::schema(), usize::schema()] {
        assert_eq!(integer, json!({"type": "integer"}));
    }
    assert_eq!(f32::schema(), json!({"type": "number"}));
    assert_eq!(
        Vec::<bool>::schema(),
        json!({"type": "array", "items": {"type": "boolean"}})
    );
    assert_eq!(
        Option::<bool>::schema(),
        json!({"anyOf": [{"type": "boolean"}, {"type": "null"}]})
    );
}

#[derive(Schema)]
#[allow(dead_code)]
struct Wind {
    speed: f64,
}

#[derive(Schema)]
#[allow(dead_code)]
struct Weather {
    city: String,
    rain: Option<bool>,
    wind: Wind,
    gusts: Vec<Wind>,
}

#[test]
fn a_struct_lists_every_field_as_required() {
    let wind = json!({
        "type": "object",
        "properties": {"speed": {"type": "number"}},
        "required": ["speed"],
        "additionalProperties": false
    });
    assert_eq!(
        Weather::schema(),
        json!({
            "type": "object",
            "properties": {
                "city": {"type": "string"},
                "rain": {"anyOf": [{"type": "boolean"}, {"type": "null"}]},
                "wind": wind,
                "gusts": {"type": "array", "items": wind},
            },
            "required": ["city", "rain", "wind", "gusts"],
            "additionalProperties": false
        })
    );
}

/// A place.
#[derive(Schema)]
#[allow(dead_code)]
struct Place {
    /// The name,
    /// as written.
    name: String,
    /// Left out when unknown.
    zip: Option<String>,
}

/// How warm.
#[derive(Schema)]
#[allow(dead_code)]
enum Warmth {
    Cold,
    Warm,
}

#[test]
fn doc_comments_are_descriptions() {
    let schema = Place::schema();
    assert_eq!(schema["description"], "A place.");
    assert_eq!(
        schema["properties"]["name"]["description"],
        "The name,\nas written."
    );
    assert_eq!(
        schema["properties"]["zip"]["description"],
        "Left out when unknown."
    );
    assert_eq!(
        Warmth::schema(),
        json!({"type": "string", "enum": ["Cold", "Warm"], "description": "How warm."})
    );
}

#[derive(Schema)]
struct Empty {}

#[derive(Schema)]
#[allow(dead_code)]
struct Raw {
    r#type: bool,
}

#[test]
fn an_empty_struct_is_an_object_without_properties() {
    assert_eq!(
        Empty::schema(),
        json!({"type": "object", "properties": {}, "required": [], "additionalProperties": false})
    );
}

#[test]
fn a_raw_identifier_loses_r_hash() {
    assert_eq!(Raw::schema()["required"], json!(["type"]));
}

/// The keys of the schema and of what serde writes, both sorted.
fn keys<T: Schema + Serialize>(value: T) -> (Vec<String>, Vec<String>) {
    let mut schema: Vec<String> = T::schema()["properties"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let written = serde_json::to_value(value).unwrap();
    let mut written: Vec<String> = written.as_object().unwrap().keys().cloned().collect();
    schema.sort();
    written.sort();
    (schema, written)
}

macro_rules! names_match {
    ($($module:ident: $rule:literal),*) => {$(
        mod $module {
            use super::*;

            #[derive(Schema, Serialize, Default)]
            #[serde(rename_all = $rule)]
            struct Fields {
                user_id: u8,
                a2_b: u8,
                x: u8,
                #[serde(rename = "Own Name")]
                renamed: u8,
            }

            #[derive(Schema, Serialize)]
            #[serde(rename_all = $rule)]
            enum Variants {
                UserId,
                A2B,
                X,
                HTTPServer,
                #[serde(rename = "Own Name")]
                Renamed,
            }

            #[test]
            fn names_match_serde() {
                let (schema, written) = keys(Fields::default());
                assert_eq!(schema, written);
                let written: Vec<Value> = [
                    Variants::UserId,
                    Variants::A2B,
                    Variants::X,
                    Variants::HTTPServer,
                    Variants::Renamed,
                ]
                .iter()
                .map(|variant| serde_json::to_value(variant).unwrap())
                .collect();
                assert_eq!(Variants::schema()["enum"], Value::Array(written));
            }
        }
    )*};
}

names_match!(
    lower: "lowercase",
    upper: "UPPERCASE",
    pascal: "PascalCase",
    camel: "camelCase",
    snake: "snake_case",
    screaming_snake: "SCREAMING_SNAKE_CASE",
    kebab: "kebab-case",
    screaming_kebab: "SCREAMING-KEBAB-CASE"
);

#[derive(Schema, serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Accepted {
    #[serde(default)]
    count: u8,
    #[serde(alias = "label")]
    name: String,
}

#[test]
fn default_alias_and_deny_unknown_fields_are_accepted() {
    assert_eq!(Accepted::schema()["required"], json!(["count", "name"]));
}

#[derive(Schema)]
#[allow(dead_code)]
struct A {
    b: Vec<B>,
}

#[derive(Schema)]
#[allow(dead_code)]
struct B {
    a: Vec<A>,
}

#[test]
#[should_panic(expected = "recursive")]
fn recursion_through_another_type_panics() {
    A::schema();
}

#[test]
fn properties_keep_the_order_of_the_fields() {
    // A model writes the fields in this order, so "reasoning before answer" has to stay.
    #[derive(Schema)]
    #[allow(dead_code)]
    struct Ordered {
        reasoning: String,
        answer: String,
        also: bool,
    }
    let text = serde_json::to_string(&Ordered::schema()["properties"]).unwrap();
    let at = |name: &str| text.find(name).unwrap();
    assert!(
        at("reasoning") < at("answer") && at("answer") < at("also"),
        "{text}"
    );
}
