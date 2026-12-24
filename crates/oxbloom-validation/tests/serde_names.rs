//! The derive reports the names serde reads: `rename`, `rename_all` with every convention, the
//! `deserialize` forms, `flatten`, `alias`, `skip` and the serde attributes it ignores.

use oxbloom_validation::{CustomError, Validate};
use serde::{Deserialize, Serialize};

/// The paths of the errors of `value`; empty when it is valid.
fn paths<T: Validate>(value: &T) -> Vec<String> {
    match value.validate() {
        Ok(()) => Vec::new(),
        Err(errors) => errors
            .errors()
            .iter()
            .map(|error| error.path().to_owned())
            .collect(),
    }
}

/// The keys serde writes for `value`, sorted.
fn keys<T: Serialize>(value: &T) -> Vec<String> {
    let json = serde_json::to_value(value).expect("serializes");
    let mut keys: Vec<String> = json
        .as_object()
        .expect("an object")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

macro_rules! convention {
    ($name:ident, $rule:literal) => {
        #[derive(Default, Serialize, Deserialize, Validate)]
        #[serde(rename_all = $rule)]
        struct $name {
            #[validate(length(min = 1))]
            user_id: String,
            #[validate(length(min = 1))]
            x: String,
            #[validate(length(min = 1))]
            a2_b: String,
            #[validate(length(min = 1))]
            r#type: String,
        }
    };
}

convention!(Lower, "lowercase");
convention!(Upper, "UPPERCASE");
convention!(Pascal, "PascalCase");
convention!(Camel, "camelCase");
convention!(Snake, "snake_case");
convention!(ScreamingSnake, "SCREAMING_SNAKE_CASE");
convention!(Kebab, "kebab-case");
convention!(ScreamingKebab, "SCREAMING-KEBAB-CASE");

/// Checks that the four failing fields of `value` report the keys serde writes.
fn same_names<T: Default + Serialize + Validate>(expected: [&str; 4]) {
    let value = T::default();
    let mut reported = paths(&value);
    assert_eq!(reported.len(), 4);
    reported.sort();
    assert_eq!(reported, keys(&value));
    let mut expected: Vec<String> = expected.iter().map(|key| (*key).to_owned()).collect();
    expected.sort();
    assert_eq!(reported, expected);
}

#[test]
fn rename_all_matches_serde_for_every_convention() {
    same_names::<Lower>(["user_id", "x", "a2_b", "type"]);
    same_names::<Upper>(["USER_ID", "X", "A2_B", "TYPE"]);
    same_names::<Pascal>(["UserId", "X", "A2B", "Type"]);
    same_names::<Camel>(["userId", "x", "a2B", "type"]);
    same_names::<Snake>(["user_id", "x", "a2_b", "type"]);
    same_names::<ScreamingSnake>(["USER_ID", "X", "A2_B", "TYPE"]);
    same_names::<Kebab>(["user-id", "x", "a2-b", "type"]);
    same_names::<ScreamingKebab>(["USER-ID", "X", "A2-B", "TYPE"]);
}

#[derive(Default, Serialize, Deserialize, Validate)]
#[serde(rename_all = "camelCase")]
struct Renamed {
    #[serde(rename = "ID")]
    #[validate(length(min = 1))]
    user_id: String,
    #[validate(length(min = 1))]
    display_name: String,
}

#[test]
fn rename_wins_over_rename_all() {
    let renamed = Renamed::default();
    assert_eq!(paths(&renamed), ["ID", "displayName"]);
    assert_eq!(keys(&renamed), ["ID", "displayName"]);
}

#[derive(Serialize, Deserialize, Validate)]
struct Forms {
    #[serde(rename(deserialize = "d", serialize = "s"))]
    #[validate(length(min = 1))]
    field: String,
}

#[derive(Deserialize, Validate)]
#[serde(rename_all(deserialize = "camelCase"))]
struct DeserializeOnly {
    #[validate(length(min = 1))]
    user_id: String,
}

#[derive(Deserialize, Validate)]
#[serde(rename_all(serialize = "UPPERCASE", deserialize = "kebab-case"))]
struct BothForms {
    #[serde(rename(deserialize = "given"))]
    #[validate(length(min = 1))]
    first_name: String,
    #[validate(length(min = 1))]
    last_name: String,
}

#[test]
fn deserialize_forms_are_read() {
    let forms: Forms = serde_json::from_str(r#"{"d": ""}"#).expect("reads the key d");
    assert_eq!(paths(&forms), ["d"]);
    assert_eq!(
        keys(&Forms {
            field: String::new()
        }),
        ["s"]
    );

    let only: DeserializeOnly = serde_json::from_str(r#"{"userId": ""}"#).expect("camelCase");
    assert_eq!(paths(&only), ["userId"]);

    let both: BothForms =
        serde_json::from_str(r#"{"given": "", "last-name": ""}"#).expect("kebab-case");
    assert_eq!(paths(&both), ["given", "last-name"]);
}

#[derive(Default, Deserialize, Validate)]
struct Meta {
    #[validate(length(min = 1))]
    name: String,
}

fn meta_is_named(meta: &Meta) -> Result<(), CustomError> {
    if meta.name.is_empty() {
        Err(CustomError::with_code("unnamed", "must have a name"))
    } else {
        Ok(())
    }
}

#[derive(Default, Deserialize, Validate)]
struct WithFlatten {
    #[validate(length(min = 1))]
    title: String,
    #[serde(flatten)]
    #[validate(nested, custom = "meta_is_named")]
    meta: Meta,
}

#[test]
fn flatten_adds_no_segment() {
    let body: WithFlatten =
        serde_json::from_str(r#"{"title": "", "name": ""}"#).expect("flattened");
    let errors = body.validate().unwrap_err();
    let all: Vec<(&str, &str)> = errors
        .errors()
        .iter()
        .map(|e| (e.path(), e.code()))
        .collect();
    assert_eq!(
        all,
        [("title", "length"), ("name", "length"), ("", "unnamed")]
    );
}

#[derive(Deserialize, Validate)]
struct Aliased {
    #[serde(alias = "nick")]
    #[validate(length(min = 1))]
    name: String,
    #[serde(rename = "handle", alias = "login")]
    #[validate(length(min = 1))]
    user: String,
}

#[test]
fn alias_is_ignored_and_the_path_is_the_canonical_name() {
    let body: Aliased =
        serde_json::from_str(r#"{"nick": "", "login": ""}"#).expect("aliases are read");
    assert_eq!(paths(&body), ["name", "handle"]);
}

fn default_name() -> String {
    String::new()
}

mod as_text {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &u32, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&value.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields, bound(deserialize = ""))]
struct Unrelated {
    #[serde(default)]
    #[validate(length(min = 1))]
    a: String,
    #[serde(default = "default_name")]
    #[validate(length(min = 1))]
    b: String,
    #[serde(with = "as_text")]
    #[validate(range(min = 1))]
    c: u32,
    #[serde(alias = "dee")]
    #[validate(length(min = 1))]
    d: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[validate(length(min = 1))]
    e: Option<String>,
}

#[test]
fn unrelated_serde_attributes_are_ignored() {
    let body: Unrelated =
        serde_json::from_str(r#"{"c": "0", "dee": "", "e": ""}"#).expect("deserializes");
    assert_eq!(paths(&body), ["a", "b", "c", "d", "e"]);
    assert!(serde_json::from_str::<Unrelated>(r#"{"c": "1", "d": "", "z": 1}"#).is_err());
}

#[derive(Deserialize, Validate)]
struct Skipped {
    #[serde(skip)]
    cache: u32,
    #[serde(skip_deserializing)]
    seen: bool,
    #[validate(length(min = 1))]
    name: String,
}

#[test]
fn skipped_fields_without_rules_are_left_alone() {
    let body: Skipped = serde_json::from_str(r#"{"name": ""}"#).expect("deserializes");
    assert_eq!((body.cache, body.seen), (0, false));
    assert_eq!(paths(&body), ["name"]);
}

macro_rules! odd_names {
    ($name:ident, $rule:literal) => {
        #[derive(Default, Serialize, Validate)]
        #[serde(rename_all = $rule)]
        struct $name {
            #[validate(length(min = 1))]
            _private_x: String,
            #[validate(length(min = 1))]
            x_1: String,
            #[validate(length(min = 1))]
            a_b_c: String,
        }
    };
}

odd_names!(OddLower, "lowercase");
odd_names!(OddUpper, "UPPERCASE");
odd_names!(OddPascal, "PascalCase");
odd_names!(OddCamel, "camelCase");
odd_names!(OddSnake, "snake_case");
odd_names!(OddScreamingSnake, "SCREAMING_SNAKE_CASE");
odd_names!(OddKebab, "kebab-case");
odd_names!(OddScreamingKebab, "SCREAMING-KEBAB-CASE");

/// Checks that the failing fields of `value` report the keys serde writes.
fn same_as_serde<T: Default + Serialize + Validate>() {
    let value = T::default();
    let mut reported = paths(&value);
    reported.sort();
    assert_eq!(reported, keys(&value));
}

#[test]
fn odd_field_names_match_serde_for_every_convention() {
    same_as_serde::<OddLower>();
    same_as_serde::<OddUpper>();
    same_as_serde::<OddPascal>();
    same_as_serde::<OddCamel>();
    same_as_serde::<OddSnake>();
    same_as_serde::<OddScreamingSnake>();
    same_as_serde::<OddKebab>();
    same_as_serde::<OddScreamingKebab>();
}

#[derive(Serialize, Deserialize, Validate)]
#[serde(rename_all(serialize = "UPPERCASE"))]
struct OutputOnly {
    #[serde(rename(serialize = "s"))]
    shown: String,
    count: u32,
}

#[derive(Serialize, Deserialize, Validate)]
struct Split {
    #[serde(rename(serialize = "s"))]
    #[serde(rename(deserialize = "d"))]
    #[validate(length(min = 1))]
    field: String,
}

#[derive(Deserialize, Validate)]
#[serde(rename_all(serialize = "UPPERCASE"))]
#[serde(rename_all(deserialize = "camelCase"))]
struct SplitAll {
    #[validate(length(min = 1))]
    user_id: String,
}

#[test]
fn serialize_only_names_without_rules_and_split_forms_are_accepted() {
    let output = OutputOnly {
        shown: String::new(),
        count: 0,
    };
    assert_eq!(output.validate(), Ok(()));
    assert_eq!(keys(&output), ["COUNT", "s"]);

    let split: Split = serde_json::from_str(r#"{"d": ""}"#).expect("reads the key d");
    assert_eq!(paths(&split), ["d"]);
    assert_eq!(keys(&split), ["s"]);

    let all: SplitAll = serde_json::from_str(r#"{"userId": ""}"#).expect("camelCase");
    assert_eq!(paths(&all), ["userId"]);
}
