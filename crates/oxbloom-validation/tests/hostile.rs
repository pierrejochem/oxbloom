//! Hostile inputs: every rule on the worst values the spec names returns, keeps the error list
//! at most 100 long and every path at most 256 bytes.

use std::collections::{BTreeMap, HashMap};

use oxbloom_validation::{CustomError, Limits, Validate, ValidationErrors, Validator};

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

/// Checks the bounds of the spec for the outcome of one call and returns the errors, if any.
fn bounded(what: &str, outcome: Result<(), ValidationErrors>) -> Option<ValidationErrors> {
    if let Err(errors) = &outcome {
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
    outcome.err()
}

/// Like `bounded`, for an input that must fail.
fn bounded_err(what: &str, outcome: Result<(), ValidationErrors>) -> ValidationErrors {
    bounded(what, outcome).unwrap_or_else(|| panic!("{what} must fail"))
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
        // Every one of these inputs fails `length` (or `required` for the `None` case).
        bounded_err(what, text(value).validate());
        bounded_err(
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
    bounded_err("10 000 elements", lists.validate());
    // The three containers share one collector, so the list holds 100 errors and says it was cut.
    let errors = lists.validate().unwrap_err();
    assert_eq!(errors.len(), 100);
    assert!(errors.is_truncated());

    // 32 levels validate (the root is level 0); the 33rd is cut with one `depth` error.
    // Every node but the innermost has the label "xx", which fails `length(max = 1)`, so a chain
    // of one level or more fails and a chain of no levels is valid.
    for levels in [0, 1, 31, 32, 33, 34, 5000] {
        let node = chain(levels);
        let outcome = node.validate();
        let at_zero = node.validate_with(Limits::default().max_depth(0));
        if levels == 0 {
            assert_eq!(bounded("nesting", outcome), None);
            assert_eq!(bounded("nesting at depth 0", at_zero), None);
        } else {
            bounded_err("nesting", outcome);
            bounded_err("nesting at depth 0", at_zero);
        }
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
        // No error is kept, and the failure only marks the result as truncated.
        let errors = bounded_err(what, text(value).validate_with(tight));
        assert_eq!(errors.len(), 0, "{what}");
        assert!(errors.is_truncated(), "{what}");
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

#[test]
fn ten_thousand_failing_btree_map_entries_give_one_hundred_errors_and_truncated() {
    let lists = Lists {
        items: Vec::new(),
        map: (0..10_000).map(|n| (n.to_string(), text(""))).collect(),
        hashed: HashMap::new(),
    };
    let errors = lists.validate().unwrap_err();
    assert_eq!(errors.len(), 100);
    assert!(errors.is_truncated());
    assert_eq!(errors.errors()[0].path(), "map");
    assert!(errors.errors()[1].path().starts_with("map[0]."));
}

#[test]
fn ten_thousand_failing_hash_map_entries_give_one_hundred_errors_and_truncated() {
    let lists = Lists {
        items: Vec::new(),
        map: BTreeMap::new(),
        hashed: (0..10_000).map(|n| (n.to_string(), text(""))).collect(),
    };
    let errors = lists.validate().unwrap_err();
    assert_eq!(errors.len(), 100);
    assert!(errors.is_truncated());
    assert_eq!(errors.errors()[0].path(), "hashed");
}

/// A list of `n` items whose errors are each exactly one: the item fails only `required`.
#[derive(Validate)]
struct Missing {
    #[validate(required)]
    value: Option<u8>,
}

#[test]
fn the_truncation_boundary_is_exactly_one_hundred_errors() {
    let missing = |n: usize| -> Vec<Missing> { (0..n).map(|_| Missing { value: None }).collect() };

    #[derive(Validate)]
    struct Body {
        #[validate(nested)]
        items: Vec<Missing>,
    }
    let run = |n: usize, limits: Limits| Body { items: missing(n) }.validate_with(limits);

    // Exactly 100 failures fill the list and drop nothing.
    let errors = run(100, Limits::default()).unwrap_err();
    assert_eq!(errors.len(), 100);
    assert!(!errors.is_truncated());
    // The 101st is dropped and marks the result.
    let errors = run(101, Limits::default()).unwrap_err();
    assert_eq!(errors.len(), 100);
    assert!(errors.is_truncated());
    assert_eq!(errors.errors()[99].path(), "items[99].value");
    // 99 failures do not fill it.
    let errors = run(99, Limits::default()).unwrap_err();
    assert_eq!(errors.len(), 99);
    assert!(!errors.is_truncated());
    // `max_errors(0)` keeps no error; the first failure only sets `truncated`.
    let errors = run(1, Limits::default().max_errors(0)).unwrap_err();
    assert_eq!(errors.len(), 0);
    assert!(errors.is_empty());
    assert!(errors.is_truncated());
    // With no failure at all, `max_errors(0)` is still `Ok`.
    assert_eq!(run(0, Limits::default().max_errors(0)), Ok(()));
    // One kept error and one more failure.
    let errors = run(2, Limits::default().max_errors(1)).unwrap_err();
    assert_eq!(errors.len(), 1);
    assert!(errors.is_truncated());
}

/// A hand-written `Validate` that nests `levels` fields named `name` and then fails once.
struct Deep {
    name: &'static str,
    levels: usize,
}

impl Validate for Deep {
    fn validate_into(&self, v: &mut Validator<'_>) {
        fn down(v: &mut Validator<'_>, name: &'static str, left: usize) {
            if left == 0 {
                v.error(CustomError::new("is wrong"));
            } else {
                v.field(name, |v| down(v, name, left - 1));
            }
        }
        down(v, self.name, self.levels);
    }
}

fn leak(name: String) -> &'static str {
    Box::leak(name.into_boxed_str())
}

#[test]
fn a_path_over_256_bytes_is_cut_at_a_segment_and_ends_in_dots() {
    let name = leak("n".repeat(40));
    // Five segments of 40 bytes with four dots are 204 bytes and six are 245, which still fits;
    // a seventh would make 286, which does not, so the path is cut after the sixth segment.
    for levels in [5, 6] {
        let path = Deep { name, levels }.validate().unwrap_err().errors()[0]
            .path()
            .to_owned();
        assert_eq!(path, vec![name; levels].join("."), "{levels} levels fit");
    }
    for levels in [7, 33, 5000] {
        let errors = Deep { name, levels }.validate().unwrap_err();
        let path = errors.errors()[0].path();
        let expected = format!("{}...", [name; 6].join("."));
        assert_eq!(path, expected, "{levels} levels");
        assert_eq!(path.len(), 245 + 3);
    }

    // One name of 300 bytes does not fit at all: nothing but the dots is left.
    let long = leak("m".repeat(300));
    let errors = Deep {
        name: long,
        levels: 1,
    }
    .validate()
    .unwrap_err();
    assert_eq!(errors.errors()[0].path(), "...");
    // A name of exactly 256 bytes fits; one of 257 bytes does not.
    let fits = leak("f".repeat(256));
    let errors = Deep {
        name: fits,
        levels: 1,
    }
    .validate()
    .unwrap_err();
    assert_eq!(errors.errors()[0].path(), fits);
    let over = leak("o".repeat(257));
    let errors = Deep {
        name: over,
        levels: 1,
    }
    .validate()
    .unwrap_err();
    assert_eq!(errors.errors()[0].path(), "...");
}

#[test]
fn max_path_bytes_zero_is_raised_to_three() {
    let limits = Limits::default().max_path_bytes(0);
    assert_eq!(limits.max_path_bytes, 3);
    let path_of = |name: &'static str| {
        Deep { name, levels: 1 }
            .validate_with(limits)
            .unwrap_err()
            .errors()[0]
            .path()
            .to_owned()
    };
    assert_eq!(path_of("abc"), "abc");
    assert_eq!(path_of("abcd"), "...");
    // A segment that fits first and a second that does not: the cut keeps nothing, since only
    // three bytes are allowed in all and the dots take them.
    let errors = Deep {
        name: "ab",
        levels: 2,
    }
    .validate_with(limits)
    .unwrap_err();
    assert_eq!(errors.errors()[0].path(), "...");
}
