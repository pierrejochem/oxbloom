//! The derive `#[derive(Validate)]` on plain Rust types: every rule on plain and `Option`
//! fields, nesting through the containers, the container `custom`, the error order, the depth
//! limit and the hygiene of the generated code.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use oxbloom_validation::{CustomError, Validate, ValidationErrors};

/// The errors of `value` as `(path, code)` pairs; empty when it is valid.
fn report<T: Validate>(value: &T) -> Vec<(String, &'static str)> {
    match value.validate() {
        Ok(()) => Vec::new(),
        Err(errors) => pairs(&errors),
    }
}

fn pairs(errors: &ValidationErrors) -> Vec<(String, &'static str)> {
    errors
        .errors()
        .iter()
        .map(|error| (error.path().to_owned(), error.code()))
        .collect()
}

/// Shorthand for the expected `(path, code)` pairs.
fn expect(items: &[(&str, &'static str)]) -> Vec<(String, &'static str)> {
    items
        .iter()
        .map(|(path, code)| ((*path).to_owned(), *code))
        .collect()
}

#[derive(Validate)]
struct Item {
    #[validate(length(min = 1))]
    name: String,
}

impl Item {
    fn good() -> Item {
        Item {
            name: "tea".to_owned(),
        }
    }

    fn bad() -> Item {
        Item {
            name: String::new(),
        }
    }
}

fn is_even(value: &u32) -> Result<(), CustomError> {
    if value.is_multiple_of(2) {
        Ok(())
    } else {
        Err(CustomError::new("must be even"))
    }
}

#[derive(Validate)]
struct Plain {
    #[validate(length(min = 2, max = 3))]
    name: String,
    #[validate(range(min = 1, max = 10))]
    count: u32,
    #[validate(pattern = "[a-z]+")]
    slug: String,
    #[validate(email)]
    email: String,
    #[validate(custom = "is_even")]
    even: u32,
    #[validate(nested)]
    item: Item,
}

#[test]
fn each_rule_reports_its_code_on_plain_fields() {
    let good = Plain {
        name: "ada".to_owned(),
        count: 10,
        slug: "tea".to_owned(),
        email: "ada@example.com".to_owned(),
        even: 4,
        item: Item::good(),
    };
    assert_eq!(good.validate(), Ok(()));

    let bad = Plain {
        name: "a".to_owned(),
        count: 11,
        slug: "Tea".to_owned(),
        email: "ada".to_owned(),
        even: 3,
        item: Item::bad(),
    };
    let errors = bad.validate().unwrap_err();
    assert_eq!(
        pairs(&errors),
        expect(&[
            ("name", "length"),
            ("count", "range"),
            ("slug", "pattern"),
            ("email", "email"),
            ("even", "custom"),
            ("item.name", "length"),
        ])
    );
    let messages: Vec<&str> = errors.errors().iter().map(|e| e.message()).collect();
    assert_eq!(
        messages,
        [
            "must have at least 2 and at most 3 characters",
            "must be between 1 and 10",
            "has an invalid format",
            "must be a valid email address",
            "must be even",
            "must have at least 1 character",
        ]
    );
}

#[derive(Validate)]
struct Optional {
    #[validate(required, length(min = 2, max = 3))]
    name: Option<String>,
    #[validate(range(min = 1, max = 10))]
    count: Option<u32>,
    #[validate(pattern = "[a-z]+")]
    slug: Option<String>,
    #[validate(email)]
    email: std::option::Option<String>,
    #[validate(custom = "is_even")]
    even: core::option::Option<u32>,
    #[validate(nested)]
    item: ::std::option::Option<Item>,
}

#[test]
fn each_rule_skips_none_and_checks_some() {
    let none = Optional {
        name: None,
        count: None,
        slug: None,
        email: None,
        even: None,
        item: None,
    };
    assert_eq!(report(&none), expect(&[("name", "required")]));

    let good = Optional {
        name: Some("ada".to_owned()),
        count: Some(1),
        slug: Some("tea".to_owned()),
        email: Some("ada@example.com".to_owned()),
        even: Some(2),
        item: Some(Item::good()),
    };
    assert_eq!(good.validate(), Ok(()));

    let bad = Optional {
        name: Some("abcd".to_owned()),
        count: Some(0),
        slug: Some("1".to_owned()),
        email: Some("@".to_owned()),
        even: Some(1),
        item: Some(Item::bad()),
    };
    assert_eq!(
        report(&bad),
        expect(&[
            ("name", "length"),
            ("count", "range"),
            ("slug", "pattern"),
            ("email", "email"),
            ("even", "custom"),
            ("item.name", "length"),
        ])
    );
}

#[derive(Validate)]
struct Required {
    #[validate(required)]
    name: Option<String>,
    #[validate(required)]
    tags: Option<Vec<String>>,
}

#[derive(Validate)]
struct RequiredNonEmpty {
    #[validate(required, length(min = 1))]
    name: Option<String>,
    #[validate(required, length(min = 1))]
    tags: Option<Vec<String>>,
}

#[test]
fn required_fails_none_and_passes_empty() {
    let errors = Required {
        name: None,
        tags: None,
    }
    .validate()
    .unwrap_err();
    assert_eq!(
        pairs(&errors),
        expect(&[("name", "required"), ("tags", "required")])
    );
    assert_eq!(errors.errors()[0].message(), "must not be missing");

    let empty = Required {
        name: Some(String::new()),
        tags: Some(vec![]),
    };
    assert_eq!(empty.validate(), Ok(()));

    let empty = RequiredNonEmpty {
        name: Some(String::new()),
        tags: Some(vec![]),
    };
    assert_eq!(
        report(&empty),
        expect(&[("name", "length"), ("tags", "length")])
    );
    let missing = RequiredNonEmpty {
        name: None,
        tags: None,
    };
    assert_eq!(
        report(&missing),
        expect(&[("name", "required"), ("tags", "required")])
    );
}

#[derive(Validate)]
struct Skips {
    #[validate(length(min = 1, max = 2))]
    name: Option<String>,
    #[validate(range(min = 1))]
    count: Option<i32>,
}

#[test]
fn length_and_range_skip_none() {
    let none = Skips {
        name: None,
        count: None,
    };
    assert_eq!(none.validate(), Ok(()));
    let bad = Skips {
        name: Some(String::new()),
        count: Some(0),
    };
    assert_eq!(
        report(&bad),
        expect(&[("name", "length"), ("count", "range")])
    );
}

#[derive(Validate)]
struct Wide {
    #[validate(range(min = -170141183460469231731687303715884105727))]
    low: i128,
    #[validate(range(max = 340282366920938463463374607431768211454))]
    high: u128,
    #[validate(range(max = 9007199254740993))]
    exact: i64,
}

#[test]
fn range_is_exact_for_i128_and_u128() {
    let edge = Wide {
        low: i128::MIN + 1,
        high: u128::MAX - 1,
        exact: 9_007_199_254_740_993,
    };
    assert_eq!(edge.validate(), Ok(()));
    let over = Wide {
        low: i128::MIN,
        high: u128::MAX,
        exact: 9_007_199_254_740_994,
    };
    assert_eq!(
        report(&over),
        expect(&[("low", "range"), ("high", "range"), ("exact", "range")])
    );
    let errors = over.validate().unwrap_err();
    assert_eq!(
        errors.errors()[0].message(),
        "must be at least -170141183460469231731687303715884105727"
    );
}

#[derive(Validate)]
struct Floats {
    #[validate(range(min = 0.0, max = 1.0))]
    ratio: f32,
    #[validate(range(min = -1.5))]
    offset: f64,
}

#[test]
fn nan_fails_a_derived_float_range() {
    let good = Floats {
        ratio: 0.5,
        offset: -1.5,
    };
    assert_eq!(good.validate(), Ok(()));
    let nan = Floats {
        ratio: f32::NAN,
        offset: f64::NAN,
    };
    assert_eq!(
        report(&nan),
        expect(&[("ratio", "range"), ("offset", "range")])
    );
    let low = Floats {
        ratio: -0.1,
        offset: -1.6,
    };
    assert_eq!(
        report(&low),
        expect(&[("ratio", "range"), ("offset", "range")])
    );
}

#[derive(Validate)]
struct Patterns {
    #[validate(pattern = "a|b")]
    alternation: String,
    #[validate(pattern = "^abc$")]
    anchored: String,
    #[validate(pattern = r"[a-z]+\d")]
    raw: String,
}

#[test]
fn pattern_matches_the_whole_value() {
    let good = Patterns {
        alternation: "a".to_owned(),
        anchored: "abc".to_owned(),
        raw: "ab1".to_owned(),
    };
    assert_eq!(good.validate(), Ok(()));
    let bad = Patterns {
        alternation: "ab".to_owned(),
        anchored: "abcabc".to_owned(),
        raw: "ab1x".to_owned(),
    };
    assert_eq!(
        report(&bad),
        expect(&[
            ("alternation", "pattern"),
            ("anchored", "pattern"),
            ("raw", "pattern"),
        ])
    );
    let b = Patterns {
        alternation: "b".to_owned(),
        ..good
    };
    assert_eq!(b.validate(), Ok(()));
}

fn fail_one(_: &str) -> Result<(), CustomError> {
    Err(CustomError::new("fails first"))
}

fn fail_two(_: &str) -> Result<(), CustomError> {
    Err(CustomError::new("fails second"))
}

fn fail_x(_: &u8) -> Result<(), CustomError> {
    Err(CustomError::new("fails in the child"))
}

fn fail_whole(_: &Ordered) -> Result<(), CustomError> {
    Err(CustomError::new("fails as a whole"))
}

#[derive(Validate)]
struct Child {
    #[validate(custom = "fail_x")]
    x: u8,
}

#[derive(Validate)]
#[validate(custom = "fail_whole")]
struct Ordered {
    #[validate(custom = "fail_one", length(max = 1), custom = "fail_two")]
    a: String,
    #[validate(nested)]
    b: Child,
}

#[test]
fn error_order_is_declaration_then_rule_order() {
    let ordered = Ordered {
        a: "ab".to_owned(),
        b: Child { x: 0 },
    };
    let errors = ordered.validate().unwrap_err();
    let all: Vec<(&str, &str, &str)> = errors
        .errors()
        .iter()
        .map(|e| (e.path(), e.code(), e.message()))
        .collect();
    assert_eq!(
        all,
        [
            ("a", "custom", "fails first"),
            ("a", "length", "must have at most 1 character"),
            ("a", "custom", "fails second"),
            ("b.x", "custom", "fails in the child"),
            ("", "custom", "fails as a whole"),
        ]
    );
}

#[derive(Validate)]
struct Containers {
    #[validate(nested)]
    items: Vec<Item>,
    #[validate(nested)]
    maybe: Vec<Option<Item>>,
    #[validate(nested)]
    boxed: Option<Box<Item>>,
    #[validate(nested)]
    shared: Arc<Item>,
    #[validate(nested)]
    queue: VecDeque<Item>,
    #[validate(nested)]
    tree: BTreeMap<String, Item>,
    #[validate(nested)]
    hash: HashMap<String, Item>,
}

#[test]
fn nested_through_every_container() {
    let containers = Containers {
        items: vec![Item::good(), Item::bad()],
        maybe: vec![None, Some(Item::bad())],
        boxed: Some(Box::new(Item::bad())),
        shared: Arc::new(Item::bad()),
        queue: VecDeque::from([Item::good(), Item::bad()]),
        tree: BTreeMap::from([
            ("b".to_owned(), Item::bad()),
            ("a".to_owned(), Item::good()),
        ]),
        hash: HashMap::from([
            ("b".to_owned(), Item::bad()),
            ("a".to_owned(), Item::good()),
        ]),
    };
    assert_eq!(
        report(&containers),
        expect(&[
            ("items[1].name", "length"),
            ("maybe[1].name", "length"),
            ("boxed.name", "length"),
            ("shared.name", "length"),
            ("queue[1].name", "length"),
            ("tree[1].name", "length"),
            ("hash[1].name", "length"),
        ])
    );
    let fine = Containers {
        items: vec![],
        maybe: vec![None],
        boxed: None,
        shared: Arc::new(Item::good()),
        queue: VecDeque::new(),
        tree: BTreeMap::new(),
        hash: HashMap::new(),
    };
    assert_eq!(fine.validate(), Ok(()));
}

fn ordered_window(window: &Window) -> Result<(), CustomError> {
    if window.start <= window.end {
        Ok(())
    } else {
        Err(CustomError::with_code("order", "must start before it ends"))
    }
}

#[derive(Validate)]
#[validate(custom = "ordered_window")]
struct Window {
    start: u32,
    end: u32,
}

#[derive(Validate)]
struct Booking {
    #[validate(nested)]
    inner: Window,
}

#[test]
fn container_custom_reports_at_the_struct_path() {
    assert_eq!(Window { start: 1, end: 2 }.validate(), Ok(()));
    assert_eq!(
        report(&Window { start: 3, end: 2 }),
        expect(&[("", "order")])
    );
    let booking = Booking {
        inner: Window { start: 3, end: 2 },
    };
    assert_eq!(report(&booking), expect(&[("inner", "order")]));
}

mod checks {
    use oxbloom_validation::CustomError;

    pub fn not_blank(value: &str) -> Result<(), CustomError> {
        if value.trim().is_empty() {
            Err(CustomError::with_code("blank", "must not be blank"))
        } else {
            Ok(())
        }
    }
}

#[derive(Validate)]
struct Titles {
    #[validate(custom = "checks::not_blank")]
    title: String,
    #[validate(custom = "checks::not_blank")]
    subtitle: Option<String>,
}

#[test]
fn custom_on_string_field_takes_str() {
    let good = Titles {
        title: "Tea".to_owned(),
        subtitle: None,
    };
    assert_eq!(good.validate(), Ok(()));
    let blank = Titles {
        title: " ".to_owned(),
        subtitle: Some("\t".to_owned()),
    };
    assert_eq!(
        report(&blank),
        expect(&[("title", "blank"), ("subtitle", "blank")])
    );
}

#[derive(Validate)]
struct Patch {
    #[validate(required)]
    title: Option<Option<String>>,
    #[validate(nested)]
    item: Option<Option<Item>>,
}

#[test]
fn double_option_unwraps_one_level() {
    let missing = Patch {
        title: None,
        item: None,
    };
    assert_eq!(report(&missing), expect(&[("title", "required")]));
    let null = Patch {
        title: Some(None),
        item: Some(None),
    };
    assert_eq!(null.validate(), Ok(()));
    let set = Patch {
        title: Some(Some("tea".to_owned())),
        item: Some(Some(Item::bad())),
    };
    assert_eq!(report(&set), expect(&[("item.name", "length")]));
}

/// A module that shadows every name generated code could use without an absolute path.
#[allow(dead_code, non_camel_case_types)]
mod hostile {
    use ::oxbloom_validation::{CustomError, Validate};

    pub struct Option;
    pub struct Some;
    pub struct None;
    pub struct Result;
    pub struct Ok;
    pub struct Err;
    pub struct Validator;
    pub struct LazyLock;
    pub struct Regex;
    pub struct AsRef;
    pub struct str;
    pub struct usize;
    pub mod __private {}
    pub mod oxbloom_validation {}
    pub mod core {}
    pub mod std {}

    pub fn letters(value: &::core::primitive::str) -> ::core::result::Result<(), CustomError> {
        if value.contains('x') {
            ::core::result::Result::Err(CustomError::new("must not contain x"))
        } else {
            ::core::result::Result::Ok(())
        }
    }

    pub fn whole(body: &Hostile) -> ::core::result::Result<(), CustomError> {
        if body.count == 4 {
            ::core::result::Result::Err(CustomError::new("must not be four"))
        } else {
            ::core::result::Result::Ok(())
        }
    }

    #[derive(Validate)]
    pub struct Leaf {
        #[validate(length(max = 1))]
        pub tag: String,
    }

    #[derive(Validate)]
    #[validate(custom = "whole")]
    pub struct Hostile {
        #[validate(
            required,
            length(min = 1, max = 3),
            pattern = "[a-z]+",
            custom = "letters"
        )]
        pub name: ::std::option::Option<String>,
        #[validate(range(min = 1, max = 5))]
        pub count: u8,
        #[validate(email)]
        pub email: String,
        #[validate(nested)]
        pub leaves: Vec<Leaf>,
    }
}

#[test]
fn generated_code_uses_absolute_paths() {
    let good = hostile::Hostile {
        name: Some("ab".to_owned()),
        count: 2,
        email: "ada@example.com".to_owned(),
        leaves: vec![hostile::Leaf {
            tag: "a".to_owned(),
        }],
    };
    assert_eq!(good.validate(), Ok(()));
    let missing = hostile::Hostile { name: None, ..good };
    assert_eq!(report(&missing), expect(&[("name", "required")]));
    let bad = hostile::Hostile {
        name: Some("xxxx".to_owned()),
        count: 4,
        email: "nope".to_owned(),
        leaves: vec![hostile::Leaf {
            tag: "ab".to_owned(),
        }],
    };
    assert_eq!(
        report(&bad),
        expect(&[
            ("name", "length"),
            ("name", "custom"),
            ("email", "email"),
            ("leaves[0].tag", "length"),
            ("", "custom"),
        ])
    );
    let pattern = hostile::Hostile {
        name: Some("A1".to_owned()),
        count: 9,
        ..bad
    };
    assert_eq!(
        report(&pattern),
        expect(&[
            ("name", "pattern"),
            ("count", "range"),
            ("email", "email"),
            ("leaves[0].tag", "length"),
        ])
    );
}

#[derive(Validate)]
struct Node {
    #[validate(nested)]
    child: Option<Box<Node>>,
}

impl Node {
    /// A root with `levels` nested children below it.
    fn chain(levels: usize) -> Node {
        let mut node = Node { child: None };
        for _ in 0..levels {
            node = Node {
                child: Some(Box::new(node)),
            };
        }
        node
    }
}

#[test]
fn depth_through_the_derive() {
    assert_eq!(Node::chain(32).validate(), Ok(()));
    let errors = Node::chain(33).validate().unwrap_err();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors.errors()[0].code(), "depth");
    assert_eq!(errors.errors()[0].path(), vec!["child"; 33].join("."));
}

fn macro_whole(_: &FromMacro) -> Result<(), CustomError> {
    Err(CustomError::with_code("whole", "fails as a whole"))
}

/// Derives `Validate` on a struct whose rules arrive through `tt` fragments, so the rule tokens
/// carry the syntax context of this macro rather than that of the derive.
macro_rules! validated {
    ($name:ident, [$($whole:tt)*], [$($name_rules:tt)*], [$($count_rules:tt)*], [$($item_rules:tt)*]) => {
        #[derive(Validate)]
        #[validate($($whole)*)]
        struct $name {
            #[validate($($name_rules)*)]
            name: Option<String>,
            #[validate($($count_rules)*)]
            count: u8,
            #[validate($($item_rules)*)]
            items: Vec<Item>,
        }
    };
}

validated!(
    FromMacro,
    [custom = "macro_whole"],
    [
        required,
        length(min = 2),
        pattern = "[a-z]+",
        email,
        custom = "checks::not_blank"
    ],
    [range(min = 1, max = 9)],
    [length(max = 3), nested]
);

#[test]
fn rules_from_macro_rules_fragments_resolve() {
    let body = FromMacro {
        name: Some("a".to_owned()),
        count: 0,
        items: vec![Item::bad()],
    };
    assert_eq!(
        report(&body),
        expect(&[
            ("name", "length"),
            ("name", "email"),
            ("count", "range"),
            ("items[0].name", "length"),
            ("", "whole"),
        ])
    );
    let missing = FromMacro {
        name: None,
        count: 1,
        items: vec![],
    };
    assert_eq!(
        report(&missing),
        expect(&[("name", "required"), ("", "whole")])
    );
}

#[derive(Validate)]
struct Borrowed {
    #[validate(length(min = 2, max = 3))]
    text: &'static str,
    #[validate(length(min = 2, max = 3))]
    boxed: Box<str>,
    #[validate(length(min = 2, max = 3))]
    shared: Arc<str>,
    #[validate(length(min = 2, max = 3))]
    cow: std::borrow::Cow<'static, str>,
    #[validate(length(max = 1))]
    items: Box<[u8]>,
    #[validate(length(max = 1))]
    list: &'static [u8],
}

#[test]
fn length_works_through_references_boxes_arcs_and_cows() {
    let good = Borrowed {
        text: "ab",
        boxed: "héé".into(),
        shared: Arc::from("🙂🙂"),
        cow: "abc".into(),
        items: Box::new([1]),
        list: &[],
    };
    assert_eq!(good.validate(), Ok(()));
    let bad = Borrowed {
        text: "a",
        boxed: "abcd".into(),
        shared: Arc::from(""),
        cow: String::from("abcd").into(),
        items: Box::new([1, 2]),
        list: &[1, 2],
    };
    let errors = bad.validate().unwrap_err();
    assert_eq!(
        pairs(&errors),
        expect(&[
            ("text", "length"),
            ("boxed", "length"),
            ("shared", "length"),
            ("cow", "length"),
            ("items", "length"),
            ("list", "length"),
        ])
    );
    assert_eq!(
        errors.errors()[1].message(),
        "must have at least 2 and at most 3 characters"
    );
    assert_eq!(errors.errors()[4].message(), "must have at most 1 element");
}
