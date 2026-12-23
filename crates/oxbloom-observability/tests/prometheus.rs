//! Tests for the Prometheus renderer and the JSON views of the registry.

mod common;

use std::time::Duration;

use common::{Sample, parse_exposition};
use oxbloom_observability::{MeterRegistry, Tags};

fn find<'a>(samples: &'a [Sample], name: &str, labels: &[(&str, &str)]) -> &'a Sample {
    samples
        .iter()
        .find(|s| {
            s.name == name
                && s.labels.len() == labels.len()
                && labels.iter().all(|(k, v)| s.label(k) == Some(*v))
        })
        .unwrap_or_else(|| panic!("no sample {name} {labels:?}"))
}

fn filter(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn counter_ends_in_total_and_has_help_and_type_once() {
    let registry = MeterRegistry::default();
    registry
        .describe_meter("shop.orders", "Orders placed.", None)
        .unwrap();
    registry
        .counter("shop.orders", Tags::of([("status", "paid")]))
        .unwrap()
        .add(3);
    registry
        .counter("shop.orders", Tags::of([("status", "open")]))
        .unwrap()
        .increment();
    let text = registry.render_prometheus();
    assert_eq!(
        text.matches("# HELP shop_orders_total Orders placed.\n")
            .count(),
        1
    );
    assert_eq!(
        text.matches("# TYPE shop_orders_total counter\n").count(),
        1
    );
    let samples = parse_exposition(&text);
    assert_eq!(
        find(&samples, "shop_orders_total", &[("status", "paid")]).value,
        3.0
    );
    assert_eq!(
        find(&samples, "shop_orders_total", &[("status", "open")]).value,
        1.0
    );
    assert!(text.contains("shop_orders_total{status=\"paid\"} 3\n"));
}

#[test]
fn timer_is_a_histogram_in_seconds_with_inf_bucket_sum_count_and_max_gauge() {
    let registry = MeterRegistry::default();
    let timer = registry
        .timer("http.client", Tags::of([("method", "GET")]))
        .unwrap();
    timer.record(Duration::from_millis(5));
    timer.record(Duration::from_millis(200));
    let text = registry.render_prometheus();
    assert!(text.contains("# TYPE http_client_seconds histogram\n"));
    assert!(text.contains("# TYPE http_client_seconds_max gauge\n"));
    let samples = parse_exposition(&text);
    let buckets: Vec<&Sample> = samples
        .iter()
        .filter(|s| s.name == "http_client_seconds_bucket")
        .collect();
    assert_eq!(buckets.len(), 12);
    assert_eq!(buckets.last().unwrap().label("le"), Some("+Inf"));
    assert_eq!(buckets.last().unwrap().value, 2.0);
    // A value equal to a bound is in that bound's bucket, and the counts are cumulative.
    let at = |le: &str| {
        find(
            &samples,
            "http_client_seconds_bucket",
            &[("method", "GET"), ("le", le)],
        )
        .value
    };
    assert_eq!(at("0.005"), 1.0);
    assert_eq!(at("0.1"), 1.0);
    assert_eq!(at("0.25"), 2.0);
    let counts: Vec<f64> = buckets.iter().map(|s| s.value).collect();
    assert!(counts.windows(2).all(|w| w[0] <= w[1]));
    assert_eq!(
        find(&samples, "http_client_seconds_count", &[("method", "GET")]).value,
        2.0
    );
    let sum = find(&samples, "http_client_seconds_sum", &[("method", "GET")]).value;
    assert!((sum - 0.205).abs() < 1e-9, "sum was {sum}");
    let max = find(&samples, "http_client_seconds_max", &[("method", "GET")]).value;
    assert!((max - 0.2).abs() < 1e-9, "max was {max}");
}

#[test]
fn output_is_sorted_and_stable() {
    let registry = MeterRegistry::default();
    registry
        .counter("zeta.hits", Tags::none())
        .unwrap()
        .increment();
    registry
        .counter("alpha.hits", Tags::of([("b", "2"), ("a", "1")]))
        .unwrap()
        .increment();
    registry
        .counter("alpha.hits", Tags::of([("a", "0"), ("b", "9")]))
        .unwrap()
        .increment();
    registry.gauge("mid.level", Tags::none()).unwrap().set(1.5);
    let first = registry.render_prometheus();
    assert_eq!(first, registry.render_prometheus());
    let lines: Vec<&str> = first.lines().filter(|l| !l.starts_with('#')).collect();
    let alpha0 = lines
        .iter()
        .position(|l| l.starts_with("alpha_hits_total{a=\"0\",b=\"9\"}"))
        .unwrap();
    let alpha1 = lines
        .iter()
        .position(|l| l.starts_with("alpha_hits_total{a=\"1\",b=\"2\"}"))
        .unwrap();
    let mid = lines
        .iter()
        .position(|l| l.starts_with("mid_level 1.5"))
        .unwrap();
    let zeta = lines
        .iter()
        .position(|l| l.starts_with("zeta_hits_total 1"))
        .unwrap();
    assert!(alpha0 < alpha1 && alpha1 < mid && mid < zeta);
    assert!(first.ends_with('\n'));
}

#[test]
fn label_values_escape_backslash_quote_and_line_feed() {
    let registry = MeterRegistry::default();
    registry
        .counter("esc.test", Tags::of([("v", "a\\b\"c\nd")]))
        .unwrap()
        .increment();
    let text = registry.render_prometheus();
    assert!(
        text.contains("esc_test_total{v=\"a\\\\b\\\"c\\nd\"} 1\n"),
        "{text}"
    );
    let samples = parse_exposition(&text);
    assert_eq!(
        find(&samples, "esc_test_total", &[("v", "a\\b\"c\nd")]).value,
        1.0
    );
}

#[test]
fn help_text_escapes_backslash_and_line_feed_but_not_quotes() {
    let registry = MeterRegistry::default();
    registry
        .describe_meter("help.test", "line one\nline \"two\" \\ end", None)
        .unwrap();
    registry
        .counter("help.test", Tags::none())
        .unwrap()
        .increment();
    let text = registry.render_prometheus();
    assert!(
        text.contains("# HELP help_test_total line one\\nline \"two\" \\\\ end\n"),
        "{text}"
    );
    let samples = parse_exposition(&text);
    assert_eq!(find(&samples, "help_test_total", &[]).value, 1.0);
}

#[test]
fn hostile_tag_value_cannot_add_a_line_or_leave_its_label() {
    let hostile = "a\"b\nc}{x=\"y";
    let registry = MeterRegistry::default();
    registry
        .counter("evil.counter", Tags::of([("who", hostile)]))
        .unwrap()
        .increment();
    registry
        .timer("evil.timer", Tags::of([("who", hostile)]))
        .unwrap()
        .record(Duration::from_millis(1));
    registry
        .gauge("evil.gauge", Tags::of([("who", hostile)]))
        .unwrap()
        .set(2.0);
    let text = registry.render_prometheus();
    // Every line parses, and the parser accepts only HELP, TYPE and sample lines.
    let samples = parse_exposition(&text);
    let evil: Vec<&Sample> = samples
        .iter()
        .filter(|s| s.name.starts_with("evil_"))
        .collect();
    // One counter, one gauge, 12 buckets, sum, count and max of the timer.
    assert_eq!(evil.len(), 1 + 1 + 12 + 3);
    for s in &evil {
        let keys: Vec<&str> = s.labels.iter().map(|(k, _)| k.as_str()).collect();
        assert!(keys == ["who"] || keys == ["who", "le"], "labels {keys:?}");
        assert_eq!(s.label("who"), Some(hostile));
        assert!(s.label("x").is_none());
    }
    assert!(!samples.iter().any(|s| s.name == "x" || s.name == "c"));
    // The raw line feed never appears inside a sample line, so no extra line exists.
    let data_lines = text.lines().filter(|l| !l.starts_with('#')).count();
    assert_eq!(data_lines, samples.len());
    assert!(text.contains("a\\\"b\\nc}{x=\\\"y"));
}

#[test]
fn numbers_are_valid_for_special_floats() {
    let registry = MeterRegistry::default();
    registry
        .gauge("odd.pos", Tags::none())
        .unwrap()
        .set(f64::INFINITY);
    registry
        .gauge("odd.neg", Tags::none())
        .unwrap()
        .set(f64::NEG_INFINITY);
    registry
        .gauge("odd.nan", Tags::none())
        .unwrap()
        .set(f64::NAN);
    registry.gauge("odd.small", Tags::none()).unwrap().set(0.1);
    let text = registry.render_prometheus();
    assert!(text.contains("odd_pos +Inf\n"));
    assert!(text.contains("odd_neg -Inf\n"));
    assert!(text.contains("odd_nan NaN\n"));
    assert!(text.contains("odd_small 0.1\n"));
    let samples = parse_exposition(&text);
    assert!(find(&samples, "odd_nan", &[]).value.is_nan());
}

#[test]
fn the_dropped_counter_is_exported_with_zero() {
    let text = MeterRegistry::default().render_prometheus();
    let samples = parse_exposition(&text);
    assert_eq!(
        find(
            &samples,
            "oxbloom_metrics_dropped_total",
            &[("reason", "max-series")]
        )
        .value,
        0.0
    );
}

#[test]
fn describe_returns_count_total_time_max_for_a_timer() {
    let registry = MeterRegistry::default();
    registry
        .describe_meter("job.run", "Job runs.", None)
        .unwrap();
    let a = registry
        .timer("job.run", Tags::of([("queue", "mail")]))
        .unwrap();
    let b = registry
        .timer("job.run", Tags::of([("queue", "sms")]))
        .unwrap();
    a.record(Duration::from_millis(500));
    b.record(Duration::from_millis(1500));
    b.record(Duration::from_millis(500));
    let view = registry.describe("job.run", &[]).unwrap();
    assert_eq!(view.name, "job.run");
    assert_eq!(view.description, "Job runs.");
    assert_eq!(view.base_unit.as_deref(), Some("seconds"));
    let stats: Vec<(&str, f64)> = view
        .measurements
        .iter()
        .map(|m| (m.statistic, m.value))
        .collect();
    assert_eq!(stats, [("COUNT", 3.0), ("TOTAL_TIME", 2.5), ("MAX", 1.5)]);
    assert_eq!(
        view.available_tags,
        [(
            "queue".to_owned(),
            vec!["mail".to_owned(), "sms".to_owned()]
        )]
    );
}

#[test]
fn describe_counters_and_gauges() {
    let registry = MeterRegistry::default();
    registry.counter("c.one", Tags::none()).unwrap().add(4);
    registry.gauge("g.one", Tags::none()).unwrap().set(2.5);
    let c = registry.describe("c.one", &[]).unwrap();
    assert_eq!(c.measurements.len(), 1);
    assert_eq!(
        (c.measurements[0].statistic, c.measurements[0].value),
        ("COUNT", 4.0)
    );
    assert!(c.available_tags.is_empty());
    assert_eq!(c.description, "");
    let g = registry.describe("g.one", &[]).unwrap();
    assert_eq!(
        (g.measurements[0].statistic, g.measurements[0].value),
        ("VALUE", 2.5)
    );
}

#[test]
fn describe_filters_by_tag_and_returns_none_without_a_match() {
    let registry = MeterRegistry::default();
    for (m, s) in [("GET", "200"), ("GET", "500"), ("POST", "200")] {
        registry
            .counter("req.count", Tags::of([("method", m), ("status", s)]))
            .unwrap()
            .increment();
    }
    let view = registry
        .describe("req.count", &filter(&[("method", "GET")]))
        .unwrap();
    assert_eq!(view.measurements[0].value, 2.0);
    assert_eq!(
        view.available_tags,
        [
            ("method".to_owned(), vec!["GET".to_owned()]),
            (
                "status".to_owned(),
                vec!["200".to_owned(), "500".to_owned()]
            ),
        ]
    );
    assert!(
        registry
            .describe("req.count", &filter(&[("method", "PUT")]))
            .is_none()
    );
    assert!(
        registry
            .describe("req.count", &filter(&[("nokey", "x")]))
            .is_none()
    );
    assert!(
        registry
            .describe(
                "req.count",
                &filter(&[("method", "GET"), ("status", "404")])
            )
            .is_none()
    );
    assert!(registry.describe("unknown.name", &[]).is_none());
    assert!(registry.describe("Not A Name", &[]).is_none());
    assert!(registry.describe(&"a".repeat(10_000), &[]).is_none());
}

#[test]
fn names_are_sorted() {
    let registry = MeterRegistry::default();
    registry.gauge("b.two", Tags::none()).unwrap();
    registry.counter("a.one", Tags::none()).unwrap();
    registry.timer("c.three", Tags::none()).unwrap();
    let names = registry.names();
    assert!(names.windows(2).all(|w| w[0] < w[1]));
    for expected in ["a.one", "b.two", "c.three", "oxbloom.metrics.dropped"] {
        assert!(names.iter().any(|n| n == expected), "missing {expected}");
    }
}

#[test]
fn names_and_describe_do_not_call_an_unrelated_gauge_fn() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let registry = MeterRegistry::default();
    registry
        .gauge_fn("other.level", Tags::none(), move || {
            seen.fetch_add(1, Ordering::SeqCst);
            1.0
        })
        .unwrap();
    registry
        .counter("mine.hits", Tags::none())
        .unwrap()
        .increment();
    assert!(registry.names().contains(&"other.level".to_owned()));
    assert!(registry.describe("mine.hits", &[]).is_some());
    assert!(registry.describe("unknown.name", &[]).is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    // The whole-registry render and the describe of its own name do call it.
    let _ = registry.describe("other.level", &[]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let _ = registry.render_prometheus();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
