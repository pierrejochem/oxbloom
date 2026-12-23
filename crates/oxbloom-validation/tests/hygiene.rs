//! No rule echoes the input: a failing value made of a unique marker never reaches the text
//! of an error, whichever rule rejects it.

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
        for secret in [MARK, "987654321", "777"] {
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
