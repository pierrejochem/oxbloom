//! The validation core through hand-written `Validate` impls: limits, depth, paths, the container
//! impls and the value-free errors.

use std::cell::Cell;
use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use oxbloom_validation::__private;
use oxbloom_validation::{
    CustomError, FieldError, HasLength, Limits, PATTERN_MAX_INPUT, REGEX_SIZE_LIMIT, Validate,
    ValidationErrors, Validator,
};

/// A leaf that records `fails` errors and counts how often it was validated.
struct Leaf {
    fails: usize,
    calls: Cell<usize>,
}

impl Leaf {
    fn failing(fails: usize) -> Leaf {
        Leaf {
            fails,
            calls: Cell::new(0),
        }
    }
}

impl Validate for Leaf {
    fn validate_into(&self, v: &mut Validator<'_>) {
        self.calls.set(self.calls.get() + 1);
        for _ in 0..self.fails {
            v.error(CustomError::new("bad"));
        }
    }
}

/// A chain of nested values.
struct Node {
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

impl Validate for Node {
    fn validate_into(&self, v: &mut Validator<'_>) {
        v.field("child", |v| {
            if let Some(c) = &self.child {
                v.nested(&**c)
            }
        });
    }
}

fn paths(errors: &ValidationErrors) -> Vec<&str> {
    errors.errors().iter().map(FieldError::path).collect()
}

#[test]
fn errors_stop_at_max_errors_and_mark_truncated() {
    let errors = Leaf::failing(100).validate().unwrap_err();
    assert_eq!(errors.len(), 100);
    assert!(!errors.is_truncated());

    let errors = Leaf::failing(101).validate().unwrap_err();
    assert_eq!(errors.len(), 100);
    assert!(errors.is_truncated());

    let errors = Leaf::failing(5)
        .validate_with(Limits::default().max_errors(3))
        .unwrap_err();
    assert_eq!(errors.len(), 3);
    assert!(errors.is_truncated());

    let errors = Leaf::failing(1)
        .validate_with(Limits::default().max_errors(0))
        .unwrap_err();
    assert!(errors.is_empty());
    assert_eq!(errors.len(), 0);
    assert!(errors.is_truncated());
}

#[test]
fn later_rules_do_not_run_after_truncation() {
    struct Body {
        calls: Cell<usize>,
    }
    impl Validate for Body {
        fn validate_into(&self, v: &mut Validator<'_>) {
            v.error(CustomError::new("first"));
            v.error(CustomError::new("second"));
            __private::custom(v, || {
                self.calls.set(self.calls.get() + 1);
                Err(CustomError::new("third"))
            });
        }
    }
    let body = Body {
        calls: Cell::new(0),
    };
    let errors = body
        .validate_with(Limits::default().max_errors(1))
        .unwrap_err();
    assert_eq!(errors.len(), 1);
    assert!(errors.is_truncated());
    assert_eq!(body.calls.get(), 0);

    let leaves: Vec<Leaf> = (0..10_000).map(|_| Leaf::failing(1)).collect();
    let errors = leaves.validate().unwrap_err();
    assert_eq!(errors.len(), 100);
    assert!(errors.is_truncated());
    let calls: usize = leaves.iter().map(|leaf| leaf.calls.get()).sum();
    assert!(calls <= 101, "{calls} leaves were validated");
}

#[test]
fn depth_is_cut_at_max_depth() {
    assert_eq!(Node::chain(32).validate(), Ok(()));

    let errors = Node::chain(33).validate().unwrap_err();
    assert_eq!(errors.len(), 1);
    let error = &errors.errors()[0];
    assert_eq!(error.code(), "depth");
    assert_eq!(error.message(), "is nested too deeply");
    assert_eq!(error.path(), vec!["child"; 33].join("."));
    assert!(!errors.is_truncated());

    let errors = Node::chain(5)
        .validate_with(Limits::default().max_depth(2))
        .unwrap_err();
    assert_eq!(paths(&errors), ["child.child.child"]);
    assert_eq!(errors.errors()[0].code(), "depth");
}

#[test]
fn length_counts_at_most_max_plus_one() {
    struct Probe {
        seen: Cell<Option<usize>>,
    }
    impl HasLength for Probe {
        const UNIT_ONE: &'static str = "probe";
        const UNIT_MANY: &'static str = "probes";
        fn length_up_to(&self, limit: usize) -> usize {
            self.seen.set(Some(limit));
            0
        }
    }
    struct Body<'a> {
        probe: &'a Probe,
        min: Option<usize>,
        max: Option<usize>,
    }
    impl Validate for Body<'_> {
        fn validate_into(&self, v: &mut Validator<'_>) {
            __private::length(v, self.probe, self.min, self.max);
        }
    }
    let probe = Probe {
        seen: Cell::new(None),
    };
    for (min, max, limit) in [
        (None, Some(200), 201),
        (Some(3), None, 3),
        (Some(3), Some(200), 201),
    ] {
        let _ = Body {
            probe: &probe,
            min,
            max,
        }
        .validate();
        assert_eq!(probe.seen.get(), Some(limit), "min {min:?}, max {max:?}");
    }

    struct Text(String);
    impl Validate for Text {
        fn validate_into(&self, v: &mut Validator<'_>) {
            __private::length(v, self.0.as_str(), None, Some(10));
        }
    }
    let errors = Text("x".repeat(1 << 20)).validate().unwrap_err();
    assert_eq!(errors.errors()[0].code(), "length");
    assert_eq!(
        errors.errors()[0].message(),
        "must have at most 10 characters"
    );
}

#[test]
fn containers_report_positions() {
    fn two() -> [Leaf; 2] {
        [Leaf::failing(1), Leaf::failing(1)]
    }
    let expected = ["[0]", "[1]"];

    assert_eq!(paths(&Vec::from(two()).validate().unwrap_err()), expected);
    let slice: &[Leaf] = &two();
    assert_eq!(paths(&slice.validate().unwrap_err()), expected);
    assert_eq!(
        paths(&VecDeque::from(two()).validate().unwrap_err()),
        expected
    );
    let boxed: Box<[Leaf]> = Box::new(two());
    assert_eq!(paths(&boxed.validate().unwrap_err()), expected);
    // The leaves count their calls in a `Cell`, so this `Arc` is never shared across threads.
    #[allow(clippy::arc_with_non_send_sync)]
    let shared: Arc<Vec<Leaf>> = Arc::new(Vec::from(two()));
    assert_eq!(paths(&shared.validate().unwrap_err()), expected);
    assert_eq!(
        paths(&Some(Vec::from(two())).validate().unwrap_err()),
        expected
    );
    let nested: Vec<Option<Leaf>> = vec![None, Some(Leaf::failing(1))];
    assert_eq!(paths(&nested.validate().unwrap_err()), ["[1]"]);
    assert_eq!(None::<Leaf>.validate(), Ok(()));

    struct List {
        items: Vec<Leaf>,
    }
    impl Validate for List {
        fn validate_into(&self, v: &mut Validator<'_>) {
            v.field("items", |v| v.nested(&self.items));
        }
    }
    let list = List {
        items: Vec::from(two()),
    };
    assert_eq!(
        paths(&list.validate().unwrap_err()),
        ["items[0]", "items[1]"]
    );
}

#[test]
fn map_keys_never_appear_in_paths() {
    let tree: BTreeMap<String, Leaf> = [
        ("KEY-SECRET-2".to_owned(), Leaf::failing(1)),
        ("KEY-SECRET-1".to_owned(), Leaf::failing(1)),
    ]
    .into_iter()
    .collect();
    let hash: HashMap<String, Leaf> = [
        ("KEY-SECRET-1".to_owned(), Leaf::failing(1)),
        ("KEY-SECRET-2".to_owned(), Leaf::failing(1)),
    ]
    .into_iter()
    .collect();
    for errors in [tree.validate().unwrap_err(), hash.validate().unwrap_err()] {
        assert_eq!(paths(&errors), ["[0]", "[1]"]);
        assert!(!errors.to_string().contains("KEY-SECRET"));
        assert!(!format!("{errors:?}").contains("KEY-SECRET"));
        for error in errors.errors() {
            assert!(!error.path().contains("KEY-SECRET"));
            assert!(!error.message().contains("KEY-SECRET"));
            assert!(!format!("{error:?}").contains("KEY-SECRET"));
        }
    }
}

#[test]
fn hash_map_errors_come_in_key_order() {
    /// A leaf whose error code tells its key, so the order is visible.
    struct Coded(&'static str);
    impl Validate for Coded {
        fn validate_into(&self, v: &mut Validator<'_>) {
            v.error(CustomError::with_code(self.0, "bad"));
        }
    }
    const CODES: [&str; 50] = [
        "k00", "k01", "k02", "k03", "k04", "k05", "k06", "k07", "k08", "k09", "k10", "k11", "k12",
        "k13", "k14", "k15", "k16", "k17", "k18", "k19", "k20", "k21", "k22", "k23", "k24", "k25",
        "k26", "k27", "k28", "k29", "k30", "k31", "k32", "k33", "k34", "k35", "k36", "k37", "k38",
        "k39", "k40", "k41", "k42", "k43", "k44", "k45", "k46", "k47", "k48", "k49",
    ];
    let mut first = HashMap::with_hasher(RandomState::new());
    for (i, code) in CODES.iter().enumerate() {
        first.insert(i, Coded(code));
    }
    let mut second = HashMap::with_hasher(RandomState::new());
    for (i, code) in CODES.iter().enumerate().rev() {
        second.insert(i, Coded(code));
    }
    let first = first.validate().unwrap_err();
    let second = second.validate().unwrap_err();
    assert_eq!(first, second);
    for (i, error) in first.errors().iter().enumerate() {
        assert_eq!(error.path(), format!("[{i}]"));
        assert_eq!(error.code(), CODES[i]);
    }
}

#[test]
fn validate_ok_when_nothing_fails() {
    assert_eq!(Leaf::failing(0).validate(), Ok(()));
    assert_eq!(Node::chain(3).validate(), Ok(()));
    assert_eq!(Vec::<Leaf>::new().validate(), Ok(()));
    assert_eq!(
        Leaf::failing(0).validate_with(Limits::default().max_errors(0)),
        Ok(())
    );
}

#[test]
fn validator_error_keeps_custom_codes() {
    struct Body;
    impl Validate for Body {
        fn validate_into(&self, v: &mut Validator<'_>) {
            v.field("title", |v| {
                v.error(CustomError::with_code("blank", "must not be blank"));
                v.error(CustomError::with_code("Not-Valid", "is odd"));
                v.error(CustomError::new("is wrong"));
            });
        }
    }
    let errors = Body.validate().unwrap_err();
    let seen: Vec<_> = errors
        .errors()
        .iter()
        .map(|e| (e.path(), e.code(), e.message()))
        .collect();
    assert_eq!(
        seen,
        [
            ("title", "blank", "must not be blank"),
            ("title", "custom", "is odd"),
            ("title", "custom", "is wrong"),
        ]
    );
    assert_eq!(errors.to_string(), "validation failed: 3 errors");
}

#[test]
fn validator_is_full_and_debug() {
    struct Body;
    impl Validate for Body {
        fn validate_into(&self, v: &mut Validator<'_>) {
            assert!(!v.is_full());
            v.field("name", |v| {
                v.error(CustomError::new("bad"));
                assert!(v.is_full());
                let debug = format!("{v:?}");
                assert!(debug.contains("\"name\""), "{debug}");
                assert!(debug.contains('1'), "{debug}");
            });
        }
    }
    let errors = Body
        .validate_with(Limits::default().max_errors(1))
        .unwrap_err();
    assert!(!errors.is_truncated());
}

#[test]
fn field_errors_and_validation_errors_debug_show_no_value() {
    struct Body {
        secret: String,
        count: u64,
    }
    impl Validate for Body {
        fn validate_into(&self, v: &mut Validator<'_>) {
            v.field("secret", |v| {
                __private::length(v, self.secret.as_str(), Some(20), None);
                __private::email(v, &self.secret);
                __private::required(v);
            });
            v.field("count", |v| {
                __private::range(v, &self.count, Some(&1), Some(&10));
            });
        }
    }
    let body = Body {
        secret: "VALUE-MARKER-7f3a".to_owned(),
        count: 987_654_321,
    };
    let errors = body.validate().unwrap_err();
    assert_eq!(errors.len(), 4);
    let texts = [format!("{errors:?}"), errors.to_string()];
    for text in texts.iter().chain(
        errors
            .errors()
            .iter()
            .map(|e| format!("{e:?} {} {}", e.path(), e.message()))
            .collect::<Vec<_>>()
            .iter(),
    ) {
        assert!(!text.contains("VALUE-MARKER"), "{text}");
        assert!(!text.contains("987654321"), "{text}");
        assert!(!text.contains("17"), "the input length leaked: {text}");
    }
}

#[test]
fn limits_and_constants_have_the_documented_values() {
    let limits = Limits::default();
    assert_eq!(
        (limits.max_errors, limits.max_depth, limits.max_path_bytes),
        (100, 32, 256)
    );
    assert_eq!(Limits::default().max_path_bytes(0).max_path_bytes, 3);
    assert_eq!(PATTERN_MAX_INPUT, 4096);
    assert_eq!(REGEX_SIZE_LIMIT, 1 << 20);
}

#[test]
fn path_is_cut_through_the_public_api() {
    struct Deep(usize);
    impl Validate for Deep {
        fn validate_into(&self, v: &mut Validator<'_>) {
            const NAME: &str = "nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn";
            fn down(v: &mut Validator<'_>, left: usize) {
                if left == 0 {
                    v.error(CustomError::new("bad"));
                } else {
                    v.field(NAME, |v| down(v, left - 1));
                }
            }
            down(v, self.0);
        }
    }
    let errors = Deep(10).validate().unwrap_err();
    let path = errors.errors()[0].path();
    assert!(path.len() <= 256);
    assert!(path.ends_with("..."));
}

#[test]
fn rule_functions_record_their_codes() {
    static DIGITS: __private::Pattern =
        __private::Pattern::new(|| __private::build_pattern("^(?:[0-9]+)$", "Body", "code"));
    struct Body;
    impl Validate for Body {
        fn validate_into(&self, v: &mut Validator<'_>) {
            __private::pattern(v, "12a", &DIGITS);
            __private::pattern(v, "123", &DIGITS);
            __private::email(v, "a@b");
            __private::email(v, "a@b.co");
            __private::range(v, &f64::NAN, Some(&0.0), None);
            __private::required(v);
            __private::custom(v, || Ok(()));
        }
    }
    let errors = Body.validate().unwrap_err();
    let codes: Vec<_> = errors.errors().iter().map(FieldError::code).collect();
    assert_eq!(codes, ["pattern", "email", "range", "required"]);
    assert!(errors.errors().iter().all(|e| e.path().is_empty()));
}
