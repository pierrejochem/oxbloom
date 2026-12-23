//! Tests for the metrics registry: names and tags, conflicts, limits, concurrency and timers.

use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::Duration;

use oxbloom_observability::{Limits, MeterError, MeterRegistry, Tags};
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
fn same_name_and_tags_share_one_meter() {
    let registry = MeterRegistry::default();
    let a = registry
        .counter("jobs.run", Tags::of([("queue", "mail")]))
        .unwrap();
    let b = registry
        .counter("jobs.run", Tags::of([("queue", "mail")]))
        .unwrap();
    a.increment();
    b.add(2);
    assert_eq!(a.count(), 3);
    assert_eq!(b.count(), 3);
    assert_eq!(registry.series_count("jobs.run"), 1);

    let other = registry
        .counter("jobs.run", Tags::of([("queue", "sms")]))
        .unwrap();
    assert_eq!(other.count(), 0);
    assert_eq!(registry.series_count("jobs.run"), 2);

    let first = registry
        .timer("jobs.time", Tags::of([("a", "1"), ("b", "2")]))
        .unwrap();
    let swapped = registry
        .timer("jobs.time", Tags::of([("b", "2"), ("a", "1")]))
        .unwrap();
    first.record(Duration::from_millis(1));
    assert_eq!(swapped.count(), 1, "the order of the tags does not matter");

    let g = registry.gauge("jobs.size", Tags::none()).unwrap();
    g.set(4.5);
    assert_eq!(
        registry.gauge("jobs.size", Tags::none()).unwrap().value(),
        4.5
    );
}

#[test]
fn a_different_kind_or_tag_key_set_is_a_conflict() {
    let registry = MeterRegistry::default();
    registry
        .counter("jobs.run", Tags::of([("queue", "mail")]))
        .unwrap();
    assert_eq!(
        registry
            .gauge("jobs.run", Tags::of([("queue", "mail")]))
            .unwrap_err(),
        MeterError::Conflict
    );
    assert_eq!(
        registry
            .timer("jobs.run", Tags::of([("queue", "mail")]))
            .unwrap_err(),
        MeterError::Conflict
    );
    assert_eq!(
        registry
            .counter("jobs.run", Tags::of([("lane", "mail")]))
            .unwrap_err(),
        MeterError::Conflict
    );
    assert_eq!(
        registry.counter("jobs.run", Tags::none()).unwrap_err(),
        MeterError::Conflict
    );
    assert_eq!(
        registry
            .counter("jobs.run", Tags::of([("queue", "mail"), ("lane", "a")]))
            .unwrap_err(),
        MeterError::Conflict
    );

    registry.gauge("pool.size", Tags::none()).unwrap();
    assert_eq!(
        registry
            .gauge_fn("pool.size", Tags::none(), || 1.0)
            .unwrap_err(),
        MeterError::Conflict,
        "a set gauge and a function gauge cannot share a series"
    );
    registry
        .gauge_fn("pool.idle", Tags::none(), || 1.0)
        .unwrap();
    assert_eq!(
        registry.gauge("pool.idle", Tags::none()).unwrap_err(),
        MeterError::Conflict
    );
}

#[test]
fn invalid_names_and_tags_are_rejected_without_echoing_them() {
    let registry = MeterRegistry::default();
    let too_long = format!("a{}", "b".repeat(100));
    for name in [
        "",
        "Jobs",
        "1jobs",
        "jobs.",
        ".jobs",
        "jobs..run",
        "jobs_run",
        "jobs-run",
        "jobs.Run",
        "jobs.1run",
        "jöbs",
        "jobs run",
        &too_long,
    ] {
        let err = registry.counter(name, Tags::none()).unwrap_err();
        assert_eq!(err, MeterError::InvalidName, "{name:?}");
        if !name.is_empty() {
            assert!(!err.to_string().contains(name), "{name:?}");
        }
    }
    let longest = "a".repeat(100);
    registry.counter(&longest, Tags::none()).unwrap();
    registry.counter("a1.b2.c", Tags::none()).unwrap();

    for key in [
        "",
        "Queue",
        "1queue",
        "_queue",
        "queue-name",
        "queue.name",
        "quëue",
    ] {
        let err = registry
            .counter("jobs.keys", Tags::of([(key, "v")]))
            .unwrap_err();
        assert_eq!(err, MeterError::InvalidTag, "{key:?}");
        if !key.is_empty() {
            assert!(!err.to_string().contains(key), "{key:?}");
        }
    }
    assert_eq!(
        registry
            .counter("jobs.dup", Tags::of([("queue", "a"), ("queue", "b")]))
            .unwrap_err(),
        MeterError::InvalidTag,
        "a key given twice is invalid"
    );
    registry
        .counter("jobs.keys", Tags::of([("queue_name2", "v")]))
        .unwrap();

    let eleven = Tags::of([
        ("a", "1"),
        ("b", "1"),
        ("c", "1"),
        ("d", "1"),
        ("e", "1"),
        ("f", "1"),
        ("g", "1"),
        ("h", "1"),
        ("i", "1"),
        ("j", "1"),
        ("k", "1"),
    ]);
    assert_eq!(
        registry.counter("jobs.many", eleven).unwrap_err(),
        MeterError::TooManyTags
    );
    let ten = Tags::of([
        ("a", "1"),
        ("b", "1"),
        ("c", "1"),
        ("d", "1"),
        ("e", "1"),
        ("f", "1"),
        ("g", "1"),
        ("h", "1"),
        ("i", "1"),
        ("j", "1"),
    ]);
    registry.counter("jobs.many", ten).unwrap();

    for err in [
        MeterError::InvalidName,
        MeterError::InvalidTag,
        MeterError::TooManyTags,
        MeterError::Conflict,
    ] {
        assert!(!err.to_string().is_empty());
    }
}

#[test]
fn long_tag_values_are_cut_on_a_char_boundary() {
    let value = "é".repeat(100);
    assert_eq!(value.len(), 200);
    let tags = Tags::of([("name", value.as_str())]);
    let (_, cut) = tags.iter().next().unwrap();
    assert_eq!(cut.len(), 128);
    assert_eq!(cut, "é".repeat(64));

    let odd = format!("a{}", "é".repeat(100));
    let tags = Tags::of([("name", odd.as_str())]);
    let (_, cut) = tags.iter().next().unwrap();
    assert_eq!(
        cut.len(),
        127,
        "a character that does not fit is left out whole"
    );

    let exact = "x".repeat(128);
    let tags = Tags::of([("name", exact.as_str())]);
    assert_eq!(tags.iter().next().unwrap().1, exact);

    let registry = MeterRegistry::default();
    let a = registry
        .counter("cut.values", Tags::of([("name", value.as_str())]))
        .unwrap();
    let longer = format!("{value}tail");
    let b = registry
        .counter("cut.values", Tags::of([("name", longer.as_str())]))
        .unwrap();
    a.increment();
    assert_eq!(b.count(), 1, "values equal after the cut share one series");
}

#[test]
fn counters_count_across_64_threads_exactly() {
    let registry = Arc::new(MeterRegistry::default());
    let barrier = Arc::new(Barrier::new(64));
    let handles: Vec<_> = (0..64)
        .map(|_| {
            let registry = Arc::clone(&registry);
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                for _ in 0..1000 {
                    registry
                        .counter("hits", Tags::of([("kind", "a")]))
                        .unwrap()
                        .increment();
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(
        registry
            .counter("hits", Tags::of([("kind", "a")]))
            .unwrap()
            .count(),
        64_000
    );
}

#[test]
fn max_series_refusal_returns_a_working_detached_meter_and_counts_a_drop() {
    let registry = registry(100, 2);
    registry.counter("calls", Tags::of([("id", "1")])).unwrap();
    registry.counter("calls", Tags::of([("id", "2")])).unwrap();
    assert_eq!(registry.dropped(), 0);

    let detached = registry.counter("calls", Tags::of([("id", "3")])).unwrap();
    detached.add(5);
    assert_eq!(detached.count(), 5, "a detached meter works for its caller");
    assert_eq!(
        registry.series_count("calls"),
        2,
        "a detached meter is not exported"
    );
    assert_eq!(registry.dropped(), 1);
    assert_eq!(
        registry
            .counter(
                "oxbloom.metrics.dropped",
                Tags::of([("reason", "max-series")])
            )
            .unwrap()
            .count(),
        1
    );

    let again = registry.counter("calls", Tags::of([("id", "3")])).unwrap();
    assert_eq!(again.count(), 0, "every refusal gives a new detached meter");
    assert_eq!(registry.dropped(), 2);

    let timer = registry.timer("waits", Tags::of([("id", "1")])).unwrap();
    timer.record(Duration::from_millis(1));
    registry.timer("waits", Tags::of([("id", "2")])).unwrap();
    let detached = registry.timer("waits", Tags::of([("id", "3")])).unwrap();
    detached.record(Duration::from_millis(3));
    assert_eq!(detached.count(), 1);
    assert_eq!(detached.total(), Duration::from_millis(3));

    registry.gauge("levels", Tags::of([("id", "1")])).unwrap();
    registry.gauge("levels", Tags::of([("id", "2")])).unwrap();
    let detached = registry.gauge("levels", Tags::of([("id", "3")])).unwrap();
    detached.set(2.0);
    assert_eq!(detached.value(), 2.0);
    registry
        .gauge_fn("levels", Tags::of([("id", "4")]), || 1.0)
        .unwrap();
    assert_eq!(registry.series_count("levels"), 2);
    assert_eq!(registry.dropped(), 5);

    assert_eq!(
        registry
            .counter("calls", Tags::of([("other", "3")]))
            .unwrap_err(),
        MeterError::Conflict,
        "the conflict check comes before the limit"
    );
}

#[test]
fn max_meters_refusal_does_the_same() {
    let registry = registry(2, 100);
    registry.counter("one", Tags::none()).unwrap();
    registry.gauge("two", Tags::none()).unwrap();
    assert_eq!(
        registry.meter_count(),
        3,
        "two meters and the dropped counter"
    );

    let detached = registry.counter("three", Tags::none()).unwrap();
    detached.increment();
    assert_eq!(detached.count(), 1);
    let timer = registry.timer("four", Tags::none()).unwrap();
    timer.record(Duration::from_secs(1));
    assert_eq!(timer.count(), 1);
    registry.gauge_fn("five", Tags::none(), || 1.0).unwrap();

    assert_eq!(registry.meter_count(), 3);
    assert_eq!(registry.series_count("three"), 0);
    assert_eq!(registry.dropped(), 3);
    assert_eq!(
        registry
            .counter(
                "oxbloom.metrics.dropped",
                Tags::of([("reason", "max-meters")])
            )
            .unwrap()
            .count(),
        3
    );
    registry.counter("one", Tags::none()).unwrap().increment();
    assert_eq!(registry.dropped(), 3, "an existing meter is still found");
}

#[test]
fn limits_hold_under_64_threads() {
    let registry = Arc::new(registry(5, 10));
    let barrier = Arc::new(Barrier::new(64));
    let handles: Vec<_> = (0..64)
        .map(|t| {
            let registry = Arc::clone(&registry);
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                for i in 0..50 {
                    let name = format!("name.n{}", (t + i) % 8);
                    let value = format!("{t}-{i}");
                    registry
                        .counter(&name, Tags::of([("id", value.as_str())]))
                        .unwrap()
                        .increment();
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let mut exported = 0;
    let mut names = 0;
    for n in 0..8 {
        let count = registry.series_count(&format!("name.n{n}"));
        assert!(count <= 10, "series {count} over the limit");
        if count > 0 {
            names += 1;
        }
        exported += count;
    }
    assert_eq!(names, 5, "the meters fill up to the limit");
    assert_eq!(exported, 50, "five names with ten series each");
    assert_eq!(
        registry.meter_count(),
        6,
        "five meters and the dropped counter"
    );
    assert_eq!(registry.dropped(), 64 * 50 - 50, "every refusal is counted");
}

#[test]
fn timer_bucket_edge_value_goes_into_its_own_bucket() {
    let registry = MeterRegistry::default();
    let timer = registry.timer("edge", Tags::none()).unwrap();
    timer.record(Duration::from_millis(5));
    timer.record(Duration::from_millis(100));
    timer.record(Duration::from_secs(10));
    let buckets = timer.buckets();
    let at = |bound: f64| buckets.iter().find(|(b, _)| *b == bound).unwrap().1;
    assert_eq!(at(0.005), 1, "5 ms goes into the 0.005 bucket");
    assert_eq!(at(0.05), 1);
    assert_eq!(at(0.1), 2, "100 ms goes into the 0.1 bucket");
    assert_eq!(at(5.0), 2);
    assert_eq!(at(10.0), 3, "10 s goes into the 10 bucket");

    let past = registry.timer("edge.past", Tags::none()).unwrap();
    past.record(Duration::from_millis(5) + Duration::from_nanos(1));
    let buckets = past.buckets();
    assert_eq!(
        buckets[0],
        (0.005, 0),
        "just above a bound goes into the next bucket"
    );
    assert_eq!(buckets[1], (0.01, 1));
}

#[test]
fn timer_buckets_are_cumulative() {
    let registry = MeterRegistry::with_limits(Limits {
        buckets: vec![0.1, 1.0],
        ..Limits::default()
    });
    let timer = registry.timer("cumulative", Tags::none()).unwrap();
    for millis in [10, 20, 500, 2000, 3000, 4000] {
        timer.record(Duration::from_millis(millis));
    }
    assert_eq!(
        timer.buckets(),
        vec![(0.1, 2), (1.0, 3), (f64::INFINITY, 6)]
    );
    assert_eq!(timer.count(), 6);
    assert_eq!(timer.total(), Duration::from_millis(9530));
    assert_eq!(timer.max(), Duration::from_secs(4));

    let defaults = MeterRegistry::default().timer("d", Tags::none()).unwrap();
    let bounds: Vec<f64> = defaults.buckets().iter().map(|(b, _)| *b).collect();
    assert_eq!(
        bounds,
        vec![
            0.005,
            0.01,
            0.025,
            0.05,
            0.1,
            0.25,
            0.5,
            1.0,
            2.5,
            5.0,
            10.0,
            f64::INFINITY
        ]
    );
}

#[test]
fn timer_guard_records_on_drop() {
    let registry = MeterRegistry::default();
    let timer = registry.timer("guarded", Tags::none()).unwrap();
    {
        let _guard = timer.start();
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(timer.count(), 1);
    assert!(timer.total() >= Duration::from_millis(2));

    let unwinding = timer.clone();
    let result = std::panic::catch_unwind(move || {
        let _guard = unwinding.start();
        panic!("the guard still records");
    });
    assert!(result.is_err());
    assert_eq!(
        timer.count(),
        2,
        "a guard dropped during a panic records too"
    );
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
