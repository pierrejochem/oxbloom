//! The warning of a refused meter. This test has its own test binary because a test thread
//! without a subscriber, running in parallel, can cache the warn callsite as off and hide the
//! event from the scoped subscriber.

use std::sync::{Arc, Mutex};

use oxbloom_observability::{Limits, MeterRegistry, Tags};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

/// A registry with the given limits and the default buckets.
fn registry(max_meters: usize, max_series: usize) -> MeterRegistry {
    MeterRegistry::with_limits(Limits {
        max_meters,
        max_series,
        ..Limits::default()
    })
}

#[test]
fn a_refusal_warns_once_per_name_without_tag_values() {
    let events = Events::default();
    let subscriber = tracing_subscriber::registry().with(events.clone());
    tracing::subscriber::with_default(subscriber, || {
        let registry = registry(1, 1);
        registry
            .counter("calls", Tags::of([("user", "first-secret")]))
            .unwrap();
        registry
            .counter("calls", Tags::of([("user", "second-secret")]))
            .unwrap();
        registry
            .counter("calls", Tags::of([("user", "third-secret")]))
            .unwrap();
        registry
            .counter("other", Tags::of([("user", "fourth-secret")]))
            .unwrap();
        registry
            .counter("other", Tags::of([("user", "fifth-secret")]))
            .unwrap();
    });
    let events = events.0.lock().unwrap();
    assert_eq!(events.len(), 2, "one event per meter name: {events:?}");
    for (target, text) in events.iter() {
        assert_eq!(target, "oxbloom::observability");
        assert!(!text.contains("secret"), "{text}");
    }
    assert!(events[0].1.contains("calls") && events[0].1.contains("max-series"));
    assert!(events[1].1.contains("other") && events[1].1.contains("max-meters"));
    assert!(events[0].1.contains('1'), "the limit is named");
}

/// Records the target and the rendered fields of each `warn` event.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<(String, String)>>>);

impl<S: Subscriber> Layer<S> for Events {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        let mut text = Text(String::new());
        event.record(&mut text);
        self.0
            .lock()
            .unwrap()
            .push((event.metadata().target().to_owned(), text.0));
    }
}

/// Collects every field of an event as `name=value` text.
struct Text(String);

impl Visit for Text {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!("{}={:?} ", field.name(), value));
    }
}
