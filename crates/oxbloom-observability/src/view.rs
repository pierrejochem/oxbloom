//! The JSON-shaped views of a meter for the actuator endpoints.

use std::collections::BTreeSet;

use crate::MeterRegistry;
use crate::name::validate_name;
use crate::registry::{MeterSnapshot, SeriesValue};

/// One statistic of a meter, such as its `COUNT`.
///
/// ```
/// use oxbloom_observability::Measurement;
///
/// let m = Measurement { statistic: "COUNT", value: 3.0 };
/// assert_eq!(m.statistic, "COUNT");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Measurement {
    /// `COUNT`, `VALUE`, `TOTAL_TIME` or `MAX`.
    pub statistic: &'static str,
    /// The value; times are in seconds.
    pub value: f64,
}

/// The description of one meter name over the series that match a filter.
///
/// ```
/// use oxbloom_observability::{MeterRegistry, Tags};
///
/// let registry = MeterRegistry::default();
/// registry.counter("shop.orders", Tags::of([("status", "paid")]))?.add(2);
/// let view = registry.describe("shop.orders", &[]).expect("the meter exists");
/// assert_eq!(view.name, "shop.orders");
/// assert_eq!(view.measurements[0].statistic, "COUNT");
/// assert_eq!(view.measurements[0].value, 2.0);
/// # Ok::<(), oxbloom_observability::MeterError>(())
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct MeterView {
    pub name: String,
    /// The description, empty when none was given.
    pub description: String,
    /// The base unit: the one given, or `seconds` for a timer without one.
    pub base_unit: Option<String>,
    pub measurements: Vec<Measurement>,
    /// Each tag key with its sorted distinct values over the matching series.
    pub available_tags: Vec<(String, Vec<String>)>,
}

impl MeterRegistry {
    /// Returns the exported meter names, sorted.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let registry = MeterRegistry::default();
    /// registry.gauge("b.level", Tags::none())?;
    /// registry.counter("a.hits", Tags::none())?;
    /// let names = registry.names();
    /// assert!(names.iter().position(|n| n == "a.hits") < names.iter().position(|n| n == "b.level"));
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        // The snapshot is sorted by name already.
        self.snapshot().into_iter().map(|m| m.name).collect()
    }

    /// Describes one meter name over the series whose tags contain every pair of `filter`.
    ///
    /// A counter gives `COUNT`, a gauge gives `VALUE`, and a timer gives `COUNT`, `TOTAL_TIME`
    /// and `MAX` in seconds; the values of several series are added up, and the maximum is the
    /// largest one. It returns `None` for an unknown name, for a name that is not a valid meter
    /// name (without any lookup), and when no series matches the filter.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let registry = MeterRegistry::default();
    /// registry.counter("req.count", Tags::of([("method", "GET")]))?.add(2);
    /// registry.counter("req.count", Tags::of([("method", "POST")]))?.add(5);
    /// let get = [("method".to_owned(), "GET".to_owned())];
    /// assert_eq!(registry.describe("req.count", &get).unwrap().measurements[0].value, 2.0);
    /// assert!(registry.describe("req.count", &[("method".to_owned(), "PUT".to_owned())]).is_none());
    /// assert!(registry.describe("no such name", &[]).is_none());
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    #[must_use]
    pub fn describe(&self, name: &str, filter: &[(String, String)]) -> Option<MeterView> {
        if validate_name(name).is_err() {
            return None;
        }
        let meter = self.snapshot().into_iter().find(|m| m.name == name)?;
        view_of(&meter, filter)
    }
}

/// Builds the view of a meter over its series that match the filter.
fn view_of(meter: &MeterSnapshot, filter: &[(String, String)]) -> Option<MeterView> {
    let matching: Vec<_> = meter
        .series
        .iter()
        .filter(|s| {
            filter
                .iter()
                .all(|(k, v)| s.tags.iter().any(|(tk, tv)| tk == k && tv == v))
        })
        .collect();
    if matching.is_empty() {
        return None;
    }
    let (mut count, mut value, mut total, mut max) = (0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);
    for series in &matching {
        match &series.value {
            SeriesValue::Counter(n) => count += *n as f64,
            SeriesValue::Gauge(v) => value += *v,
            SeriesValue::Timer(t) => {
                count += t.count as f64;
                total += t.total.as_secs_f64();
                max = max.max(t.max.as_secs_f64());
            }
        }
    }
    let measurements = match &matching[0].value {
        SeriesValue::Counter(_) => vec![Measurement {
            statistic: "COUNT",
            value: count,
        }],
        SeriesValue::Gauge(_) => vec![Measurement {
            statistic: "VALUE",
            value,
        }],
        SeriesValue::Timer(_) => vec![
            Measurement {
                statistic: "COUNT",
                value: count,
            },
            Measurement {
                statistic: "TOTAL_TIME",
                value: total,
            },
            Measurement {
                statistic: "MAX",
                value: max,
            },
        ],
    };
    // Every series of a name has the same keys, in the same order.
    let available_tags = matching[0]
        .tags
        .iter()
        .enumerate()
        .map(|(i, (key, _))| {
            let values: BTreeSet<&String> = matching.iter().map(|s| &s.tags[i].1).collect();
            (key.clone(), values.into_iter().cloned().collect())
        })
        .collect();
    let base_unit = meter.base_unit.clone().or_else(|| {
        (meter.kind == crate::registry::MeterKind::Timer).then(|| "seconds".to_owned())
    });
    Some(MeterView {
        name: meter.name.clone(),
        description: meter.description.clone(),
        base_unit,
        measurements,
        available_tags,
    })
}
