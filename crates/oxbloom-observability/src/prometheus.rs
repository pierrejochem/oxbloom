//! The Prometheus text exposition format 0.0.4 for the registry.

use std::collections::BTreeMap;
use std::fmt::Write;

use crate::MeterRegistry;
use crate::registry::{MeterKind, MeterSnapshot, SeriesSnapshot, SeriesValue};

/// The sample lines of one series, which sort by their label set.
type Lines = (Vec<(String, String)>, String);

/// One metric family: its help text, its type and its series.
struct Family {
    help: String,
    kind: &'static str,
    series: Vec<Lines>,
}

impl MeterRegistry {
    /// Renders every exported meter in the Prometheus text format 0.0.4, to be served with the
    /// content type `text/plain; version=0.0.4; charset=utf-8`.
    ///
    /// Dots in a name become underscores. A counter family ends in `_total`. A timer is a
    /// histogram in seconds, `<name>_seconds` with `_bucket`, `_sum` and `_count`, plus the gauge
    /// `<name>_seconds_max`. Each family has one `# HELP` and one `# TYPE` line. Families and
    /// series are sorted and labels are sorted by key, so the text is stable. Label values escape
    /// the backslash, the double quote and the line feed, and help text escapes the backslash and
    /// the line feed, so no tag value or description can add a line or leave its place.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let registry = MeterRegistry::default();
    /// registry.describe_meter("shop.orders", "Orders placed.", None)?;
    /// registry.counter("shop.orders", Tags::of([("status", "paid")]))?.add(2);
    /// let text = registry.render_prometheus();
    /// assert!(text.contains("# HELP shop_orders_total Orders placed.\n"));
    /// assert!(text.contains("# TYPE shop_orders_total counter\n"));
    /// assert!(text.contains("shop_orders_total{status=\"paid\"} 2\n"));
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    #[must_use]
    pub fn render_prometheus(&self) -> String {
        let mut families: BTreeMap<String, Family> = BTreeMap::new();
        for meter in self.snapshot() {
            add_meter(&mut families, &meter);
        }
        let mut out = String::new();
        for (name, mut family) in families {
            family.series.sort_by(|a, b| a.0.cmp(&b.0));
            let _ = writeln!(out, "# HELP {name} {}", escape_help(&family.help));
            let _ = writeln!(out, "# TYPE {name} {}", family.kind);
            for (_, lines) in family.series {
                out.push_str(&lines);
            }
        }
        out
    }
}

/// Adds the families of one meter name. A family whose name is already taken by another meter
/// is left out, so the output never has two `# TYPE` lines for one name.
fn add_meter(families: &mut BTreeMap<String, Family>, meter: &MeterSnapshot) {
    let base = meter.name.replace('.', "_");
    let help = if meter.description.is_empty() {
        meter.name.clone()
    } else {
        meter.description.clone()
    };
    let (name, kind) = match meter.kind {
        MeterKind::Counter => (format!("{base}_total"), "counter"),
        MeterKind::Gauge => (base.clone(), "gauge"),
        MeterKind::Timer => (format!("{base}_seconds"), "histogram"),
    };
    let mut main = Family {
        help: help.clone(),
        kind,
        series: Vec::new(),
    };
    let mut max = Family {
        help,
        kind: "gauge",
        series: Vec::new(),
    };
    for series in &meter.series {
        render_series(&name, series, &mut main, &mut max);
    }
    if let std::collections::btree_map::Entry::Vacant(slot) = families.entry(name.clone()) {
        slot.insert(main);
        if meter.kind == MeterKind::Timer {
            families.entry(format!("{name}_max")).or_insert(max);
        }
    }
}

/// Renders the lines of one series into its family, and the maximum of a timer into `max`.
fn render_series(name: &str, series: &SeriesSnapshot, main: &mut Family, max: &mut Family) {
    let tags = &series.tags;
    match &series.value {
        SeriesValue::Counter(n) => {
            main.series
                .push((tags.clone(), line(name, tags, None, &n.to_string())));
        }
        SeriesValue::Gauge(v) => {
            main.series
                .push((tags.clone(), line(name, tags, None, &number(*v))));
        }
        SeriesValue::Timer(timer) => {
            // A user tag called `le` would clash with the bucket bound, so it is renamed.
            let tags: Vec<(String, String)> = tags
                .iter()
                .map(|(k, v)| {
                    let key = if k == "le" { "exported_le" } else { k };
                    (key.to_owned(), v.clone())
                })
                .collect();
            let mut lines = String::new();
            for (bound, count) in &timer.buckets {
                lines.push_str(&line(
                    &format!("{name}_bucket"),
                    &tags,
                    Some(&number(*bound)),
                    &count.to_string(),
                ));
            }
            lines.push_str(&line(
                &format!("{name}_sum"),
                &tags,
                None,
                &number(timer.total.as_secs_f64()),
            ));
            lines.push_str(&line(
                &format!("{name}_count"),
                &tags,
                None,
                &timer.count.to_string(),
            ));
            main.series.push((tags.clone(), lines));
            max.series.push((
                tags.clone(),
                line(
                    &format!("{name}_max"),
                    &tags,
                    None,
                    &number(timer.max.as_secs_f64()),
                ),
            ));
        }
    }
}

/// Formats one sample line. The bucket bound `le`, when given, comes last.
fn line(name: &str, tags: &[(String, String)], le: Option<&str>, value: &str) -> String {
    let mut out = String::from(name);
    if !tags.is_empty() || le.is_some() {
        out.push('{');
        let mut first = true;
        for (key, value) in tags {
            if !first {
                out.push(',');
            }
            first = false;
            let _ = write!(out, "{key}=\"{}\"", escape_label(value));
        }
        if let Some(le) = le {
            if !first {
                out.push(',');
            }
            let _ = write!(out, "le=\"{le}\"");
        }
        out.push('}');
    }
    let _ = writeln!(out, " {value}");
    out
}

/// Formats a number as Prometheus reads it: the shortest text that parses back to the same value,
/// without an exponent, and `+Inf`, `-Inf` and `NaN` spelled as Prometheus spells them.
fn number(value: f64) -> String {
    if value.is_nan() {
        "NaN".to_owned()
    } else if value.is_infinite() {
        if value > 0.0 { "+Inf" } else { "-Inf" }.to_owned()
    } else {
        value.to_string()
    }
}

/// Escapes a label value: the backslash, the double quote and the line feed.
fn escape_label(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out
}

/// Escapes help text: the backslash and the line feed.
fn escape_help(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out
}
