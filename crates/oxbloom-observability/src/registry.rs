//! The `MeterRegistry`: creation and lookup of meters, the limits and the snapshot.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::name::validate_name;
use crate::{Counter, Gauge, MeterError, MetricsSettings, Tags, Timer};

/// The name of the counter of refused meters.
const DROPPED: &str = "oxbloom.metrics.dropped";
/// The tag value of a refusal because of `max-meters`.
const MAX_METERS: &str = "max-meters";
/// The tag value of a refusal because of `max-series`.
const MAX_SERIES: &str = "max-series";
/// The most names refused by `max-meters` that are remembered so that each is logged once.
/// Further refused names are counted but not logged, so the set cannot grow without bound.
const MAX_WARNED_NAMES: usize = 1024;
/// The default timer bucket bounds in seconds.
const DEFAULT_BUCKETS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// The limits of a [`MeterRegistry`] and the bucket bounds of its timers.
///
/// `max_meters` bounds the number of distinct meter names and `max_series` the number of tag
/// combinations per name. A request for a new meter over a limit returns a working meter that is
/// not exported and counts a refusal in `oxbloom.metrics.dropped`. `buckets` are the timer bucket
/// bounds in seconds; they must be finite, above zero and ascending.
///
/// ```
/// use oxbloom_observability::Limits;
///
/// let limits = Limits::default();
/// assert_eq!(limits.max_meters, 10000);
/// assert_eq!(limits.max_series, 1000);
/// assert_eq!(limits.buckets.len(), 11);
///
/// let small = Limits { max_series: 50, ..Limits::default() };
/// assert_eq!(small.max_series, 50);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Limits {
    /// The most distinct meter names. The counter `oxbloom.metrics.dropped` is not counted.
    pub max_meters: usize,
    /// The most tag combinations of one meter name.
    pub max_series: usize,
    /// The timer bucket bounds in seconds, ascending.
    pub buckets: Vec<f64>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_meters: 10000,
            max_series: 1000,
            buckets: DEFAULT_BUCKETS.to_vec(),
        }
    }
}

/// The kind of a meter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MeterKind {
    Counter,
    Gauge,
    Timer,
}

/// One exported series of a meter.
#[derive(Clone)]
enum Series {
    Counter(Counter),
    Gauge(Gauge),
    GaugeFn(Arc<dyn Fn() -> f64 + Send + Sync>),
    Timer(Timer),
}

/// All series of one meter name.
struct Family {
    kind: MeterKind,
    keys: Vec<String>,
    /// The series by their tag values, in the order of `keys`.
    series: HashMap<Vec<String>, Series>,
}

/// The description and base unit of a meter name.
#[derive(Clone, Default)]
struct Description {
    text: String,
    base_unit: Option<String>,
}

/// The state behind the registry lock.
struct State {
    families: BTreeMap<String, Family>,
    descriptions: HashMap<String, Description>,
    /// The names refused by `max-meters` that were already logged.
    warned_meters: HashSet<String>,
    /// The names refused by `max-series` that were already logged. Each is a registered name,
    /// so the set is bounded by `max-meters`.
    warned_series: HashSet<String>,
    /// Every family and sample name that the exported meters produce, with the meter name that
    /// owns it. It is how two meter names that export the same text are told apart.
    exported: HashMap<String, String>,
}

/// Returns the family and sample names that a meter of this kind exports in the Prometheus text.
fn exported_names(name: &str, kind: MeterKind) -> Vec<String> {
    let base = name.replace('.', "_");
    match kind {
        MeterKind::Counter => vec![format!("{base}_total")],
        MeterKind::Gauge => vec![base],
        MeterKind::Timer => ["", "_bucket", "_sum", "_count", "_max"]
            .iter()
            .map(|suffix| format!("{base}_seconds{suffix}"))
            .collect(),
    }
}

/// The outcome of a lookup under the lock.
enum Found {
    Series(Series),
    Refused(Refusal),
}

/// A refusal over a limit, with whether it is the first one of its name to be logged.
struct Refusal {
    reason: &'static str,
    limit: usize,
    log: bool,
}

/// The meter that a request asks for when it is new.
enum Wanted {
    Counter,
    Gauge,
    GaugeFn(Arc<dyn Fn() -> f64 + Send + Sync>),
    Timer,
}

impl Wanted {
    fn kind(&self) -> MeterKind {
        match self {
            Wanted::Counter => MeterKind::Counter,
            Wanted::Gauge | Wanted::GaugeFn(_) => MeterKind::Gauge,
            Wanted::Timer => MeterKind::Timer,
        }
    }

    /// Whether an existing series of the same kind serves this request. A set gauge and a
    /// function gauge are different meters.
    fn matches(&self, series: &Series) -> bool {
        matches!(
            (self, series),
            (Wanted::Counter, Series::Counter(_))
                | (Wanted::Gauge, Series::Gauge(_))
                | (Wanted::GaugeFn(_), Series::GaugeFn(_))
                | (Wanted::Timer, Series::Timer(_))
        )
    }
}

/// Creates, finds and lists meters.
///
/// The registry is `Send + Sync`; share it through an `Arc`. Getting a meter twice with the same
/// name and tags returns the same meter. The registry takes its lock only to create, find or list
/// meters; updating a meter never takes it.
///
/// ```
/// use std::sync::Arc;
/// use std::time::Duration;
/// use oxbloom_observability::{MeterRegistry, Tags};
///
/// let registry = Arc::new(MeterRegistry::default());
/// registry.counter("orders.placed", Tags::of([("shop", "north")]))?.increment();
/// registry.timer("orders.checkout", Tags::none())?.record(Duration::from_millis(80));
/// assert_eq!(registry.counter("orders.placed", Tags::of([("shop", "north")]))?.count(), 1);
/// # Ok::<(), oxbloom_observability::MeterError>(())
/// ```
pub struct MeterRegistry {
    state: Mutex<State>,
    max_meters: usize,
    max_series: usize,
    bounds: Arc<[f64]>,
    bound_nanos: Arc<[u64]>,
    dropped_meters: Counter,
    dropped_series: Counter,
}

impl Default for MeterRegistry {
    fn default() -> Self {
        MeterRegistry::with_limits(Limits::default())
    }
}

impl fmt::Debug for MeterRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MeterRegistry")
            .field("meters", &self.meter_count())
            .field("max_meters", &self.max_meters)
            .field("max_series", &self.max_series)
            .finish_non_exhaustive()
    }
}

impl MeterRegistry {
    /// Creates a registry with the limits and timer buckets of the settings.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, MetricsSettings, Tags};
    ///
    /// let settings = MetricsSettings { max_series: 1, ..MetricsSettings::default() };
    /// let registry = MeterRegistry::new(settings);
    /// registry.counter("logins", Tags::of([("realm", "a")]))?;
    /// registry.counter("logins", Tags::of([("realm", "b")]))?;
    /// assert_eq!(registry.series_count("logins"), 1);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn new(settings: MetricsSettings) -> MeterRegistry {
        MeterRegistry::with_limits(settings.limits())
    }

    /// Creates a registry with the given limits and timer buckets.
    ///
    /// ```
    /// use oxbloom_observability::{Limits, MeterRegistry, Tags};
    ///
    /// let registry = MeterRegistry::with_limits(Limits { max_series: 1, ..Limits::default() });
    /// registry.counter("logins", Tags::of([("realm", "a")]))?;
    /// registry.counter("logins", Tags::of([("realm", "b")]))?;
    /// assert_eq!(registry.series_count("logins"), 1);
    /// assert_eq!(registry.dropped(), 1);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn with_limits(limits: Limits) -> MeterRegistry {
        let bounds: Arc<[f64]> = limits.buckets.into();
        // A bound in seconds becomes whole nanoseconds, so 0.005 is exactly 5_000_000.
        let bound_nanos: Arc<[u64]> = bounds.iter().map(|b| (b * 1e9).round() as u64).collect();
        let dropped_meters = Counter::default();
        let dropped_series = Counter::default();
        let mut families = BTreeMap::new();
        families.insert(
            DROPPED.to_owned(),
            Family {
                kind: MeterKind::Counter,
                keys: vec!["reason".to_owned()],
                series: HashMap::from([
                    (
                        vec![MAX_METERS.to_owned()],
                        Series::Counter(dropped_meters.clone()),
                    ),
                    (
                        vec![MAX_SERIES.to_owned()],
                        Series::Counter(dropped_series.clone()),
                    ),
                ]),
            },
        );
        let descriptions = HashMap::from([(
            DROPPED.to_owned(),
            Description {
                text: "Meters that were not exported because a limit was reached.".to_owned(),
                base_unit: None,
            },
        )]);
        let exported = exported_names(DROPPED, MeterKind::Counter)
            .into_iter()
            .map(|exported| (exported, DROPPED.to_owned()))
            .collect();
        MeterRegistry {
            state: Mutex::new(State {
                families,
                descriptions,
                warned_meters: HashSet::new(),
                warned_series: HashSet::new(),
                exported,
            }),
            max_meters: limits.max_meters,
            max_series: limits.max_series,
            bounds,
            bound_nanos,
            dropped_meters,
            dropped_series,
        }
    }

    /// Returns the counter with this name and these tags, creating it on first use.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let registry = MeterRegistry::default();
    /// let a = registry.counter("mail.sent", Tags::of([("kind", "welcome")]))?;
    /// let b = registry.counter("mail.sent", Tags::of([("kind", "welcome")]))?;
    /// a.increment();
    /// assert_eq!(b.count(), 1);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn counter(&self, name: &str, tags: Tags) -> Result<Counter, MeterError> {
        match self.lookup(name, tags, Wanted::Counter)? {
            Series::Counter(counter) => Ok(counter),
            _ => unreachable!("the lookup returns a series of the wanted kind"),
        }
    }

    /// Returns the gauge with this name and these tags, creating it on first use.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let registry = MeterRegistry::default();
    /// registry.gauge("queue.size", Tags::none())?.set(7.0);
    /// assert_eq!(registry.gauge("queue.size", Tags::none())?.value(), 7.0);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn gauge(&self, name: &str, tags: Tags) -> Result<Gauge, MeterError> {
        match self.lookup(name, tags, Wanted::Gauge)? {
            Series::Gauge(gauge) => Ok(gauge),
            _ => unreachable!("the lookup returns a series of the wanted kind"),
        }
    }

    /// Registers a gauge whose value is read from `f` each time the registry is rendered.
    ///
    /// The function is called outside the registry lock, so it may use the registry itself. When
    /// the series already exists, the first function stays and `f` is dropped.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use std::sync::atomic::{AtomicUsize, Ordering};
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let connections = Arc::new(AtomicUsize::new(3));
    /// let seen = Arc::clone(&connections);
    /// let registry = MeterRegistry::default();
    /// registry.gauge_fn("pool.connections", Tags::none(), move || {
    ///     seen.load(Ordering::Relaxed) as f64
    /// })?;
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn gauge_fn(
        &self,
        name: &str,
        tags: Tags,
        f: impl Fn() -> f64 + Send + Sync + 'static,
    ) -> Result<(), MeterError> {
        self.lookup(name, tags, Wanted::GaugeFn(Arc::new(f)))
            .map(|_| ())
    }

    /// Returns the timer with this name and these tags, creating it on first use.
    ///
    /// ```
    /// use std::time::Duration;
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let registry = MeterRegistry::default();
    /// let timer = registry.timer("http.client.calls", Tags::of([("host", "billing")]))?;
    /// timer.record(Duration::from_millis(12));
    /// assert_eq!(timer.count(), 1);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn timer(&self, name: &str, tags: Tags) -> Result<Timer, MeterError> {
        match self.lookup(name, tags, Wanted::Timer)? {
            Series::Timer(timer) => Ok(timer),
            _ => unreachable!("the lookup returns a series of the wanted kind"),
        }
    }

    /// Gives a meter name a description and a base unit, which the rendered views show. The first
    /// description of a name wins; later calls change nothing. A name without a description
    /// renders an empty one.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let registry = MeterRegistry::default();
    /// registry.describe_meter("upload.bytes", "Bytes received in uploads.", Some("bytes"))?;
    /// registry.counter("upload.bytes", Tags::none())?.add(100);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn describe_meter(
        &self,
        name: &str,
        description: &str,
        base_unit: Option<&str>,
    ) -> Result<(), MeterError> {
        validate_name(name)?;
        let mut state = self.lock();
        // The descriptions are bounded like the meters, plus the dropped counter.
        if !state.descriptions.contains_key(name) && state.descriptions.len() <= self.max_meters {
            state.descriptions.insert(
                name.to_owned(),
                Description {
                    text: description.to_owned(),
                    base_unit: base_unit.map(str::to_owned),
                },
            );
        }
        Ok(())
    }

    /// Returns the number of meter requests refused because a limit was reached. It is the sum of
    /// the counter `oxbloom.metrics.dropped` over both reasons.
    ///
    /// ```
    /// use oxbloom_observability::{Limits, MeterRegistry, Tags};
    ///
    /// let registry = MeterRegistry::with_limits(Limits { max_meters: 1, ..Limits::default() });
    /// registry.counter("first", Tags::none())?;
    /// registry.counter("second", Tags::none())?;
    /// assert_eq!(registry.dropped(), 1);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn dropped(&self) -> u64 {
        self.dropped_meters
            .count()
            .saturating_add(self.dropped_series.count())
    }

    /// Returns the number of exported meter names, the counter `oxbloom.metrics.dropped`
    /// included.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let registry = MeterRegistry::default();
    /// assert_eq!(registry.meter_count(), 1);
    /// registry.counter("jobs.run", Tags::none())?;
    /// assert_eq!(registry.meter_count(), 2);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn meter_count(&self) -> usize {
        self.lock().families.len()
    }

    /// Returns the number of exported series of a meter name, or zero for an unknown name.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let registry = MeterRegistry::default();
    /// registry.counter("jobs.run", Tags::of([("queue", "a")]))?;
    /// registry.counter("jobs.run", Tags::of([("queue", "b")]))?;
    /// assert_eq!(registry.series_count("jobs.run"), 2);
    /// assert_eq!(registry.series_count("jobs.other"), 0);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn series_count(&self, name: &str) -> usize {
        self.lock()
            .families
            .get(name)
            .map_or(0, |family| family.series.len())
    }

    /// Takes the lock. A panic while it was held cannot leave the maps half changed, because
    /// every change is a single insert, so a poisoned lock is used as it is.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Validates the request, then finds or creates the series, or returns a detached meter over
    /// a limit.
    fn lookup(&self, name: &str, tags: Tags, wanted: Wanted) -> Result<Series, MeterError> {
        validate_name(name)?;
        tags.validate()?;
        let (keys, values) = tags.split();
        // The key `le` is the bucket bound of the histogram a timer is exported as.
        if wanted.kind() == MeterKind::Timer && keys.iter().any(|key| key == "le") {
            return Err(MeterError::InvalidTag);
        }
        let found = self.find_or_create(name, keys, values, &wanted)?;
        match found {
            Found::Series(series) => Ok(series),
            Found::Refused(refusal) => {
                // The log line is written after the lock is released.
                if refusal.log {
                    tracing::warn!(
                        target: "oxbloom::observability",
                        meter = name,
                        reason = refusal.reason,
                        limit = refusal.limit,
                        "A meter was not exported because a limit was reached."
                    );
                }
                Ok(self.detached(wanted))
            }
        }
    }

    /// The part of a lookup under the lock.
    fn find_or_create(
        &self,
        name: &str,
        keys: Vec<String>,
        values: Vec<String>,
        wanted: &Wanted,
    ) -> Result<Found, MeterError> {
        let mut state = self.lock();
        let state = &mut *state;
        if let Some(family) = state.families.get_mut(name) {
            if family.kind != wanted.kind() || family.keys != keys {
                return Err(MeterError::Conflict);
            }
            if let Some(series) = family.series.get(&values) {
                return if wanted.matches(series) {
                    Ok(Found::Series(series.clone()))
                } else {
                    Err(MeterError::Conflict)
                };
            }
            if family.series.len() >= self.max_series {
                self.dropped_series.increment();
                let log = state.warned_series.insert(name.to_owned());
                return Ok(Found::Refused(Refusal {
                    reason: MAX_SERIES,
                    limit: self.max_series,
                    log,
                }));
            }
            let series = self.create(wanted);
            family.series.insert(values, series.clone());
            return Ok(Found::Series(series));
        }
        // The dropped counter does not count against `max-meters`.
        if state.families.len() > self.max_meters {
            self.dropped_meters.increment();
            let log = !state.warned_meters.contains(name)
                && state.warned_meters.len() < MAX_WARNED_NAMES
                && state.warned_meters.insert(name.to_owned());
            return Ok(Found::Refused(Refusal {
                reason: MAX_METERS,
                limit: self.max_meters,
                log,
            }));
        }
        // The exported names must be free; refused meters never take names.
        let exports = exported_names(name, wanted.kind());
        if exports.iter().any(|exported| {
            state
                .exported
                .get(exported)
                .is_some_and(|owner| owner != name)
        }) {
            return Err(MeterError::Conflict);
        }
        for exported in exports {
            state.exported.insert(exported, name.to_owned());
        }
        let mut family = Family {
            kind: wanted.kind(),
            keys,
            series: HashMap::new(),
        };
        let series = if self.max_series == 0 {
            None
        } else {
            let series = self.create(wanted);
            family.series.insert(values, series.clone());
            Some(series)
        };
        state.families.insert(name.to_owned(), family);
        match series {
            Some(series) => Ok(Found::Series(series)),
            None => {
                self.dropped_series.increment();
                let log = state.warned_series.insert(name.to_owned());
                Ok(Found::Refused(Refusal {
                    reason: MAX_SERIES,
                    limit: self.max_series,
                    log,
                }))
            }
        }
    }

    /// Creates a new series of the wanted kind.
    fn create(&self, wanted: &Wanted) -> Series {
        match wanted {
            Wanted::Counter => Series::Counter(Counter::default()),
            Wanted::Gauge => Series::Gauge(Gauge::default()),
            Wanted::GaugeFn(f) => Series::GaugeFn(Arc::clone(f)),
            Wanted::Timer => Series::Timer(self.new_timer()),
        }
    }

    /// Creates a meter that works for its caller but is not exported.
    fn detached(&self, wanted: Wanted) -> Series {
        self.create(&wanted)
    }

    /// Creates a timer with the registry's buckets.
    fn new_timer(&self) -> Timer {
        Timer::new(Arc::clone(&self.bounds), Arc::clone(&self.bound_nanos))
    }

    /// Reads every exported meter, sorted by name and then by tag values. The series are copied
    /// under the lock; the values, including the gauge functions, are read after it is released.
    pub(crate) fn snapshot(&self) -> Vec<MeterSnapshot> {
        let listed: Vec<Listed> = {
            let state = self.lock();
            state
                .families
                .iter()
                .map(|(name, family)| list(&state, name, family))
                .collect()
        };
        listed.into_iter().map(finish).collect()
    }

    /// Reads one exported meter name, or returns `None` when it is unknown. Only the series of
    /// that name are copied and read, so the gauge functions of other names are not called.
    pub(crate) fn snapshot_one(&self, name: &str) -> Option<MeterSnapshot> {
        let listed = {
            let state = self.lock();
            let family = state.families.get(name)?;
            list(&state, name, family)
        };
        Some(finish(listed))
    }

    /// Returns the exported meter names, sorted, without reading any value.
    pub(crate) fn family_names(&self) -> Vec<String> {
        self.lock().families.keys().cloned().collect()
    }
}

/// Copies the series of one family, under the lock.
fn list(state: &State, name: &str, family: &Family) -> Listed {
    Listed {
        name: name.to_owned(),
        kind: family.kind,
        description: state.descriptions.get(name).cloned().unwrap_or_default(),
        keys: family.keys.clone(),
        series: family
            .series
            .iter()
            .map(|(values, series)| (values.clone(), series.clone()))
            .collect(),
    }
}

/// Reads the values of a copied family, after the lock is released.
fn finish(mut listed: Listed) -> MeterSnapshot {
    listed.series.sort_by(|a, b| a.0.cmp(&b.0));
    let keys = listed.keys;
    MeterSnapshot {
        name: listed.name,
        kind: listed.kind,
        description: listed.description.text,
        base_unit: listed.description.base_unit,
        series: listed
            .series
            .into_iter()
            .map(|(values, series)| SeriesSnapshot {
                tags: keys.iter().cloned().zip(values).collect(),
                value: read(&series),
            })
            .collect(),
    }
}

/// One meter name copied under the lock, before its values are read.
struct Listed {
    name: String,
    kind: MeterKind,
    description: Description,
    keys: Vec<String>,
    series: Vec<(Vec<String>, Series)>,
}

/// Reads the current value of a series.
fn read(series: &Series) -> SeriesValue {
    match series {
        Series::Counter(counter) => SeriesValue::Counter(counter.count()),
        Series::Gauge(gauge) => SeriesValue::Gauge(gauge.value()),
        Series::GaugeFn(f) => SeriesValue::Gauge(f()),
        Series::Timer(timer) => {
            let buckets = timer.buckets();
            SeriesValue::Timer(TimerSnapshot {
                // The count is the last cumulative bucket, so the two always agree.
                count: buckets.last().map_or(0, |b| b.1),
                total: timer.total(),
                max: timer.max(),
                buckets,
            })
        }
    }
}

/// The plain data of one meter name at the time of a snapshot.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MeterSnapshot {
    pub(crate) name: String,
    pub(crate) kind: MeterKind,
    /// The description, empty when none was given.
    pub(crate) description: String,
    pub(crate) base_unit: Option<String>,
    /// The series sorted by their tag values.
    pub(crate) series: Vec<SeriesSnapshot>,
}

/// The tags and value of one series at the time of a snapshot.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SeriesSnapshot {
    /// The pairs of a key and a value, sorted by key.
    pub(crate) tags: Vec<(String, String)>,
    pub(crate) value: SeriesValue,
}

/// The value of a series.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SeriesValue {
    Counter(u64),
    Gauge(f64),
    Timer(TimerSnapshot),
}

/// The values of a timer at the time of a snapshot.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TimerSnapshot {
    pub(crate) count: u64,
    pub(crate) total: Duration,
    pub(crate) max: Duration,
    /// Cumulative counts with the bound `f64::INFINITY` last.
    pub(crate) buckets: Vec<(f64, u64)>,
}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use super::*;

    #[test]
    fn gauge_fn_is_read_at_snapshot_and_outside_the_lock() {
        let registry = Arc::new(MeterRegistry::default());
        let weak: Weak<MeterRegistry> = Arc::downgrade(&registry);
        registry
            .gauge_fn("inner.reads", Tags::none(), move || {
                // Registering a meter here would deadlock if the lock were held.
                let registry = weak.upgrade().unwrap();
                let counter = registry.counter("inner.calls", Tags::none()).unwrap();
                counter.increment();
                counter.count() as f64
            })
            .unwrap();

        let first = registry.snapshot();
        let reads = first.iter().find(|m| m.name == "inner.reads").unwrap();
        assert_eq!(reads.kind, MeterKind::Gauge);
        assert_eq!(reads.series[0].value, SeriesValue::Gauge(1.0));
        let second = registry.snapshot();
        let reads = second.iter().find(|m| m.name == "inner.reads").unwrap();
        assert_eq!(
            reads.series[0].value,
            SeriesValue::Gauge(2.0),
            "read again each time"
        );
        assert!(second.iter().any(|m| m.name == "inner.calls"));
    }

    #[test]
    fn the_snapshot_holds_plain_sorted_data_without_detached_meters() {
        let registry = MeterRegistry::with_limits(Limits {
            max_meters: 3,
            max_series: 2,
            buckets: vec![0.1, 1.0],
        });
        registry
            .describe_meter("b.timer", "How long it takes.", Some("seconds"))
            .unwrap();
        registry
            .describe_meter("b.timer", "A later description is ignored.", None)
            .unwrap();
        registry
            .counter("a.count", Tags::of([("k", "z")]))
            .unwrap()
            .add(2);
        registry.counter("a.count", Tags::of([("k", "a")])).unwrap();
        registry
            .counter("a.count", Tags::of([("k", "detached")]))
            .unwrap()
            .add(9);
        let timer = registry.timer("b.timer", Tags::none()).unwrap();
        timer.record(Duration::from_millis(500));
        registry.gauge("c.gauge", Tags::none()).unwrap().set(1.5);
        registry.gauge("d.detached", Tags::none()).unwrap().set(3.0);

        let snapshot = registry.snapshot();
        let names: Vec<&str> = snapshot.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            ["a.count", "b.timer", "c.gauge", "oxbloom.metrics.dropped"]
        );

        let count = &snapshot[0];
        assert_eq!(count.kind, MeterKind::Counter);
        assert_eq!(count.description, "");
        assert_eq!(count.series.len(), 2, "the detached series is not exported");
        assert_eq!(count.series[0].tags, [("k".to_owned(), "a".to_owned())]);
        assert_eq!(count.series[1].value, SeriesValue::Counter(2));

        let timer = &snapshot[1];
        assert_eq!(timer.description, "How long it takes.");
        assert_eq!(timer.base_unit.as_deref(), Some("seconds"));
        assert_eq!(
            timer.series[0].value,
            SeriesValue::Timer(TimerSnapshot {
                count: 1,
                total: Duration::from_millis(500),
                max: Duration::from_millis(500),
                buckets: vec![(0.1, 0), (1.0, 1), (f64::INFINITY, 1)],
            })
        );

        let dropped = &snapshot[3];
        assert_eq!(
            dropped.series,
            [
                SeriesSnapshot {
                    tags: vec![("reason".to_owned(), "max-meters".to_owned())],
                    value: SeriesValue::Counter(1),
                },
                SeriesSnapshot {
                    tags: vec![("reason".to_owned(), "max-series".to_owned())],
                    value: SeriesValue::Counter(1),
                },
            ]
        );
        assert!(!dropped.description.is_empty());
    }
}
