//! No rule echoes the input: a failing value made of a unique marker never reaches the text
//! of an error, whichever rule rejects it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use oxbloom_validation::{CustomError, Validate, ValidationErrors};

/// The marker string, a number and the length of the long string that the failing inputs use.
const MARK: &str = "MARK7f3aq";
const NUMBER: u32 = 987_654_321;
const LONG: usize = 777;

/// Every text of `errors`: the `Display` and `Debug` of the list, and each path, code, message
/// and the `Debug` of each error.
fn texts(errors: &ValidationErrors) -> Vec<String> {
    let mut texts = vec![errors.to_string(), format!("{errors:?}")];
    for error in errors.errors() {
        texts.push(error.path().to_owned());
        texts.push(error.code().to_owned());
        texts.push(error.message().to_owned());
        texts.push(format!("{error:?}"));
    }
    texts
}

/// Fails the test when any text of `errors` holds the marker, the number or the length.
fn assert_value_free<T: Validate>(what: &str, value: &T) {
    let errors = value
        .validate()
        .expect_err(&format!("{what} must fail for this test to mean anything"));
    assert!(!errors.is_empty(), "{what}");
    for text in texts(&errors) {
        for secret in [MARK, "MARK7", "mark7f3aq", "MARK7F3AQ", "987654321", "777"] {
            assert!(!text.contains(secret), "{what} echoes {secret}: {text}");
        }
    }
}

fn no_custom(_: &str) -> Result<(), CustomError> {
    Err(CustomError::new("is refused"))
}

fn no_custom_number(_: &u32) -> Result<(), CustomError> {
    Err(CustomError::with_code("refused", "is refused"))
}

#[derive(Validate)]
struct ByLength {
    #[validate(length(max = 5))]
    name: String,
}

#[derive(Validate)]
struct ByRange {
    #[validate(range(max = 10))]
    count: u32,
}

#[derive(Validate)]
struct ByRangeMin {
    #[validate(range(min = 10))]
    count: u32,
}

#[derive(Validate)]
struct BySigned {
    #[validate(range(min = -10, max = 10))]
    delta: i64,
}

#[derive(Validate)]
struct ByFloat {
    #[validate(range(min = 0.0, max = 1.0))]
    ratio: f64,
}

#[derive(Validate)]
struct Optional {
    #[validate(length(max = 5))]
    name: Option<String>,
    #[validate(email)]
    mail: Option<String>,
    #[validate(pattern = "[0-9]+")]
    code: Option<String>,
}

#[derive(Validate)]
struct Inner {
    #[validate(length(max = 3))]
    text: String,
}

impl Inner {
    fn marked() -> Inner {
        Inner {
            text: MARK.to_owned(),
        }
    }
}

#[derive(Validate)]
struct Maps {
    #[validate(nested)]
    ordered: BTreeMap<String, Inner>,
    #[validate(nested)]
    hashed: HashMap<String, Inner>,
    #[validate(length(max = 0))]
    keys: BTreeSet<String>,
    #[validate(length(max = 3))]
    set: BTreeSet<String>,
    #[validate(length(max = 3))]
    hash_set: HashSet<String>,
}

#[derive(Validate)]
struct ByPattern {
    #[validate(pattern = "[0-9]+")]
    code: String,
}

#[derive(Validate)]
struct ByEmail {
    #[validate(email)]
    mail: String,
}

#[derive(Validate)]
struct ByRequired {
    #[validate(required)]
    // The field is never read; the test only needs a `None`.
    #[allow(dead_code)]
    name: Option<String>,
}

#[derive(Validate)]
struct ByCustom {
    #[validate(custom = "no_custom")]
    name: String,
    #[validate(custom = "no_custom_number")]
    count: u32,
}

#[derive(Validate)]
struct Outer {
    #[validate(nested)]
    inner: ByLength,
    #[validate(nested)]
    many: Vec<ByRange>,
}

#[derive(Validate)]
struct Node {
    #[validate(length(max = 5))]
    label: String,
    #[validate(nested)]
    child: Option<Box<Node>>,
}

fn chain(levels: usize, label: &str) -> Node {
    let mut node = Node {
        label: label.to_owned(),
        child: None,
    };
    for _ in 0..levels {
        node = Node {
            label: label.to_owned(),
            child: Some(Box::new(node)),
        };
    }
    node
}

#[test]
fn no_rule_echoes_the_value() {
    let marker = format!("{MARK}{MARK}");
    let long = "7".repeat(LONG);

    assert_value_free(
        "length (marker)",
        &ByLength {
            name: marker.clone(),
        },
    );
    assert_value_free("length (777 characters)", &ByLength { name: long });
    assert_value_free("range", &ByRange { count: NUMBER });
    assert_value_free("range below min", &ByRangeMin { count: 5 });
    assert_value_free(
        "range signed",
        &BySigned {
            delta: -987_654_321,
        },
    );
    assert_value_free(
        "range float",
        &ByFloat {
            ratio: 987_654_321.5,
        },
    );
    assert_value_free("range NaN", &ByFloat { ratio: f64::NAN });
    assert_value_free(
        "Option length",
        &Optional {
            name: Some(marker.clone()),
            mail: None,
            code: None,
        },
    );
    assert_value_free(
        "Option email",
        &Optional {
            name: None,
            mail: Some(format!("{MARK}@@")),
            code: None,
        },
    );
    assert_value_free(
        "Option pattern",
        &Optional {
            name: None,
            mail: None,
            code: Some(format!("{MARK}{NUMBER}")),
        },
    );
    assert_value_free(
        "map keys, map values and sets",
        &Maps {
            ordered: (0..3)
                .map(|n| (format!("{MARK}{n}"), Inner::marked()))
                .collect(),
            hashed: (0..3)
                .map(|n| (format!("{MARK}{n}"), Inner::marked()))
                .collect(),
            keys: [format!("{MARK}a")].into_iter().collect(),
            set: (0..4).map(|n| format!("{MARK}{n}")).collect(),
            hash_set: (0..4).map(|n| format!("{MARK}{n}")).collect(),
        },
    );
    assert_value_free(
        "pattern",
        &ByPattern {
            code: format!("{MARK}{NUMBER}"),
        },
    );
    assert_value_free(
        "pattern (over 4096 bytes)",
        &ByPattern {
            code: format!("{MARK}{}", "0".repeat(5000)),
        },
    );
    assert_value_free(
        "email",
        &ByEmail {
            mail: format!("{MARK}@@{NUMBER}"),
        },
    );
    assert_value_free("required", &ByRequired { name: None });
    assert_value_free(
        "custom",
        &ByCustom {
            name: marker.clone(),
            count: NUMBER,
        },
    );
    assert_value_free(
        "nested",
        &Outer {
            inner: ByLength {
                name: marker.clone(),
            },
            many: vec![ByRange { count: NUMBER }],
        },
    );
    // Level 33 is cut with a `depth` error; every level above it also fails its own `length`.
    let deep = chain(33, &marker);
    assert!(
        deep.validate()
            .unwrap_err()
            .errors()
            .iter()
            .any(|error| error.code() == "depth"),
        "the chain must reach the depth limit"
    );
    assert_value_free("depth", &deep);
}

#[derive(Validate)]
struct Capturing {
    #[validate(pattern = "(?P<secret>MARK7f3aq)x")]
    code: String,
}

#[test]
fn no_capture_appears_for_a_capturing_pattern() {
    // `MARK7f3aqy` matches the named group but not the whole pattern; the capture must not
    // reach any text.
    for input in [
        format!("{MARK}y"),
        format!("{MARK}{MARK}x"),
        MARK.to_owned(),
    ] {
        let errors = Capturing { code: input }.validate().unwrap_err();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors.errors()[0].code(), "pattern");
        for text in texts(&errors) {
            assert!(!text.contains(MARK), "{text}");
            assert!(!text.contains("secret"), "{text}");
        }
    }
    // The valid input passes and so shows nothing either.
    assert_eq!(
        Capturing {
            code: format!("{MARK}x")
        }
        .validate(),
        Ok(())
    );
}
