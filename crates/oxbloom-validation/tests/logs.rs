//! What validation logs. This test has its own test binary, and each test installs its
//! subscriber before the first event, because a test thread without a subscriber, running in
//! parallel, can cache a callsite as off and hide the event from the scoped subscriber.

use std::sync::{Arc, Mutex};

use oxbloom_validation::{CustomError, Validate};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

const MARK: &str = "MARK7f3aq";

/// One captured event: level, target, message and the fields as `(name, value)` pairs.
#[derive(Debug)]
struct Captured {
    level: tracing::Level,
    target: String,
    message: String,
    fields: Vec<(String, String)>,
}

impl Captured {
    fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, value)| value.as_str())
    }

    /// All the text of the event in one string, to look for a value in it.
    fn text(&self) -> String {
        format!("{self:?}")
    }
}

#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<Captured>>>);

impl Events {
    fn all(&self) -> std::sync::MutexGuard<'_, Vec<Captured>> {
        self.0.lock().unwrap()
    }
}

impl<S: Subscriber> Layer<S> for Events {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        self.0.lock().unwrap().push(Captured {
            level: *event.metadata().level(),
            target: event.metadata().target().to_owned(),
            message: fields.message,
            fields: fields.pairs,
        });
    }
}

#[derive(Default)]
struct Fields {
    message: String,
    pairs: Vec<(String, String)>,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_owned();
        } else {
            self.pairs.push((field.name().to_owned(), value.to_owned()));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let text = format!("{value:?}");
        if field.name() == "message" {
            self.message = text;
        } else {
            self.pairs.push((field.name().to_owned(), text));
        }
    }
}

fn refuse(_: &str) -> Result<(), CustomError> {
    Err(CustomError::new("is refused"))
}

/// Every rule, with a pattern that builds.
#[derive(Validate)]
struct Everything {
    #[validate(length(max = 3), pattern = "[0-9]+", email, custom = "refuse")]
    text: String,
    #[validate(range(max = 3))]
    number: u32,
    #[validate(required)]
    #[allow(dead_code)]
    missing: Option<String>,
    #[validate(nested)]
    inner: Vec<Inner>,
}

#[derive(Validate)]
struct Inner {
    #[validate(length(max = 3))]
    text: String,
}

/// A pattern the size limit refuses; the compile-time parse accepts it.
#[derive(Validate)]
struct Oversized {
    #[validate(pattern = r"(?:\w{1000}){20}")]
    code: String,
}

/// A second type with the same kind of pattern, to see that each one logs for itself.
#[derive(Validate)]
struct AlsoOversized {
    #[validate(length(max = 3), pattern = r"(?:\w{1000}){20}")]
    token: String,
}

#[derive(Validate)]
struct Plain {
    #[validate(pattern = "[a-z]+")]
    word: String,
}

fn failing_everything() -> Everything {
    Everything {
        text: format!("{MARK}{MARK}"),
        number: 987_654_321,
        missing: None,
        inner: vec![Inner {
            text: MARK.to_owned(),
        }],
    }
}

fn with_events(run: impl FnOnce()) -> Events {
    let events = Events::default();
    let subscriber = tracing_subscriber::registry().with(events.clone());
    tracing::subscriber::with_default(subscriber, run);
    events
}

#[test]
fn validation_logs_no_value() {
    let events = with_events(|| {
        // Every rule on marker inputs, several times: nothing is logged.
        for _ in 0..3 {
            assert!(failing_everything().validate().is_err());
            assert!(
                Plain {
                    word: MARK.to_owned()
                }
                .validate()
                .is_err()
            );
        }
        assert!(
            Plain {
                word: "letters".to_owned()
            }
            .validate()
            .is_ok()
        );
    });
    assert!(events.all().is_empty(), "{:?}", events.all());

    let events = with_events(|| {
        let marker = || Oversized {
            code: MARK.to_owned(),
        };
        // The first use builds the pattern: one `error`, then the field fails closed.
        let first = marker().validate().unwrap_err();
        assert_eq!(first.errors()[0].code(), "pattern");
        // A second use, with another value, logs nothing more, and the field still fails.
        assert!(
            Oversized {
                code: "abc".to_owned()
            }
            .validate()
            .is_err()
        );
        assert!(marker().validate().is_err());
        // Another type has its own pattern and its own event, naming its own field.
        assert!(
            AlsoOversized {
                token: format!("{MARK}{MARK}")
            }
            .validate()
            .is_err()
        );
        assert!(
            AlsoOversized {
                token: MARK.to_owned()
            }
            .validate()
            .is_err()
        );
    });
    let events = events.all();
    assert_eq!(events.len(), 2, "one event per pattern: {events:?}");
    for (event, (type_name, field)) in events
        .iter()
        .zip([("Oversized", "code"), ("AlsoOversized", "token")])
    {
        assert_eq!(event.level, tracing::Level::ERROR);
        assert_eq!(event.target, "oxbloom::validation");
        assert_eq!(event.field("type_name"), Some(type_name));
        assert_eq!(event.field("field"), Some(field));
        assert_eq!(event.field("reason"), Some("size limit"));
        assert_eq!(
            event.message,
            "validation pattern failed to build; the field fails closed"
        );
        let mut names: Vec<_> = event.fields.iter().map(|(name, _)| name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["field", "reason", "type_name"]);
        assert!(!event.text().contains(MARK), "{event:?}");
        assert!(!event.text().contains("abc"), "{event:?}");
    }
}
