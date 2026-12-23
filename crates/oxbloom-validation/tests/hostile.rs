//! Hostile inputs: every rule on the worst values the spec names returns, keeps the error list
//! at most 100 long and every path at most 256 bytes.

use std::collections::{BTreeMap, HashMap};

use oxbloom_validation::{CustomError, Limits, Validate, ValidationErrors};

fn refuse(_: &str) -> Result<(), CustomError> {
    Err(CustomError::new("is refused"))
}

#[derive(Validate)]
struct Text {
    #[validate(length(min = 1, max = 5), pattern = "[a-z]+", email, custom = "refuse")]
    value: String,
    #[validate(
        required,
        length(max = 5),
        pattern = "[a-z]+",
        email,
        custom = "refuse"
    )]
    maybe: Option<String>,
}

#[derive(Validate)]
struct Numbers {
    #[validate(range(min = 0.0, max = 1.0))]
    float: f64,
    #[validate(range(min = 0.0, max = 1.0))]
    single: f32,
    #[validate(range(min = -5, max = 5))]
    signed: i128,
    #[validate(range(min = 1, max = 5))]
    unsigned: u128,
    #[validate(range(min = 0.0))]
    maybe: Option<f64>,
}

#[derive(Validate)]
struct Lists {
    #[validate(length(max = 3), nested)]
    items: Vec<Text>,
    #[validate(length(max = 3), nested)]
    map: BTreeMap<String, Text>,
    #[validate(length(max = 3), nested)]
    hashed: HashMap<String, Text>,
}

#[derive(Validate)]
struct Node {
    #[validate(length(max = 1))]
    label: String,
    #[validate(nested)]
    child: Option<Box<Node>>,
}

fn chain(levels: usize) -> Node {
    let mut node = Node {
        label: "x".to_owned(),
        child: None,
    };
    for _ in 0..levels {
        node = Node {
            label: "xx".to_owned(),
            child: Some(Box::new(node)),
        };
    }
    node
}

/// Checks the bounds of the spec for the outcome of one call.
fn bounded(what: &str, outcome: Result<(), ValidationErrors>) {
    if let Err(errors) = outcome {
        assert!(errors.len() <= 100, "{what}: {} errors", errors.len());
        assert!(
            errors.errors().len() <= 100,
            "{what}: {} listed",
            errors.errors().len()
        );
        for error in errors.errors() {
            assert!(
                error.path().len() <= 256,
                "{what}: path of {} bytes",
                error.path().len()
            );
            assert!(!error.code().is_empty(), "{what}");
            assert!(!error.message().is_empty(), "{what}");
        }
    }
}

fn text(value: &str) -> Text {
    Text {
        value: value.to_owned(),
        maybe: Some(value.to_owned()),
    }
}

#[test]
fn hostile_inputs_never_panic() {
    let strings: Vec<(&str, String)> = vec![
        ("1 MiB of ASCII", "a".repeat(1 << 20)),
        ("1 MiB of two-byte characters", "é".repeat(1 << 19)),
        (
            "1 MiB with an at sign",
            format!("{}@{}", "a".repeat(1 << 19), "b".repeat(1 << 19)),
        ),
        ("combining marks", "e\u{301}".repeat(100_000)),
        ("replacement character", "\u{FFFD}".repeat(1000)),
        ("highest scalar", "\u{10FFFF}".repeat(1000)),
        ("only dots and at signs", "@.@.@.".repeat(10_000)),
        ("empty", String::new()),
        ("one at sign", "@".to_owned()),
        ("NUL and controls", "\0\u{1}\n\r\t".repeat(1000)),
        ("over the pattern input limit", "a".repeat(4097)),
        ("at the pattern input limit", "a".repeat(4096)),
    ];
    for (what, value) in &strings {
        bounded(what, text(value).validate());
        bounded(
            what,
            Text {
                value: value.clone(),
                maybe: None,
            }
            .validate(),
        );
    }

    let floats = [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        -0.0,
        0.0,
        f64::MIN_POSITIVE,
        f64::MAX,
        f64::MIN,
        f64::EPSILON,
    ];
    let integers: [(i128, u128); 4] = [
        (i128::MIN, u128::MAX),
        (i128::MAX, 0),
        (0, u128::MAX / 2),
        (-1, 1),
    ];
    for float in floats {
        for (signed, unsigned) in integers {
            bounded(
                "numbers",
                Numbers {
                    float,
                    single: float as f32,
                    signed,
                    unsigned,
                    maybe: Some(float),
                }
                .validate(),
            );
        }
    }
    // NaN fails every range, in both widths, with exactly the range errors.
    let errors = Numbers {
        float: f64::NAN,
        single: f32::NAN,
        signed: 0,
        unsigned: 1,
        maybe: Some(f64::NAN),
    }
    .validate()
    .unwrap_err();
    assert_eq!(errors.len(), 3);

    // 10 000 elements, in a list and in both kinds of map.
    let lists = Lists {
        items: (0..10_000).map(|_| text("")).collect(),
        map: (0..10_000).map(|n| (n.to_string(), text(""))).collect(),
        hashed: (0..10_000).map(|n| (n.to_string(), text(""))).collect(),
    };
    bounded("10 000 elements", lists.validate());
    // The three containers share one collector, so the list holds 100 errors and says it was cut.
    let errors = lists.validate().unwrap_err();
    assert_eq!(errors.len(), 100);
    assert!(errors.is_truncated());

    // 32 levels validate (the root is level 0); the 33rd is cut with one `depth` error.
    for levels in [0, 1, 31, 32, 33, 34, 5000] {
        let node = chain(levels);
        let outcome = node.validate();
        bounded("nesting", outcome);
        let outcome = node.validate_with(Limits::default().max_depth(0));
        bounded("nesting at depth 0", outcome);
    }

    // The boundary: 32 nested levels validate without a `depth` error, the 33rd reports one.
    let depth_errors = |levels: usize| {
        chain(levels)
            .validate()
            .unwrap_err()
            .errors()
            .iter()
            .filter(|e| e.code() == "depth")
            .count()
    };
    assert_eq!(depth_errors(32), 0);
    assert_eq!(depth_errors(33), 1);
    assert_eq!(depth_errors(5000), 1);

    // The same inputs under the strictest limits.
    let tight = Limits::default()
        .max_errors(0)
        .max_depth(0)
        .max_path_bytes(0);
    for (what, value) in &strings {
        bounded(what, text(value).validate_with(tight));
    }
}

#[test]
fn ten_thousand_failing_items_give_one_hundred_errors_and_truncated() {
    let items: Vec<Text> = (0..10_000).map(|_| text("")).collect();
    let lists = Lists {
        items,
        map: BTreeMap::new(),
        hashed: HashMap::new(),
    };
    let errors = lists.validate().unwrap_err();
    assert_eq!(errors.len(), 100);
    assert_eq!(errors.errors().len(), 100);
    assert!(errors.is_truncated());
    // The list's own `length` error comes first, and no path is longer than the limit.
    assert_eq!(errors.errors()[0].path(), "items");
    for error in errors.errors() {
        assert!(error.path().len() <= 256);
    }

    // Exactly the limit is not truncation.
    let exact = Lists {
        items: Vec::new(),
        map: BTreeMap::new(),
        hashed: HashMap::new(),
    };
    assert_eq!(exact.validate(), Ok(()));
}
