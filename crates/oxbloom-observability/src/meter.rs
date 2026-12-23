//! The meters: `Counter`, `Gauge`, `Timer` and the `TimerGuard` that records on drop.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// A count that only goes up, such as the number of handled requests.
///
/// Clones share the count. Updates are atomic and never take a lock.
///
/// ```
/// use oxbloom_observability::{MeterRegistry, Tags};
///
/// let registry = MeterRegistry::default();
/// let sent = registry.counter("mail.sent", Tags::none())?;
/// sent.increment();
/// sent.add(2);
/// assert_eq!(sent.count(), 3);
/// # Ok::<(), oxbloom_observability::MeterError>(())
/// ```
#[derive(Debug, Clone, Default)]
pub struct Counter {
    count: Arc<AtomicU64>,
}

impl Counter {
    /// Adds one to the count.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let counter = MeterRegistry::default().counter("jobs.done", Tags::none())?;
    /// counter.increment();
    /// assert_eq!(counter.count(), 1);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn increment(&self) {
        self.add(1);
    }

    /// Adds `amount` to the count.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let bytes = MeterRegistry::default().counter("upload.bytes", Tags::none())?;
    /// bytes.add(512);
    /// assert_eq!(bytes.count(), 512);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn add(&self, amount: u64) {
        self.count.fetch_add(amount, Ordering::Relaxed);
    }

    /// Returns the current count.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let counter = MeterRegistry::default().counter("jobs.failed", Tags::none())?;
    /// assert_eq!(counter.count(), 0);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }
}

/// A value that goes up and down, such as the size of a queue.
///
/// The value is an `f64` kept in an atomic as its bits; it starts at `0.0`. Clones share it.
///
/// ```
/// use oxbloom_observability::{MeterRegistry, Tags};
///
/// let registry = MeterRegistry::default();
/// let queue = registry.gauge("queue.size", Tags::of([("queue", "mail")]))?;
/// queue.set(12.0);
/// assert_eq!(queue.value(), 12.0);
/// # Ok::<(), oxbloom_observability::MeterError>(())
/// ```
#[derive(Debug, Clone, Default)]
pub struct Gauge {
    bits: Arc<AtomicU64>,
}

impl Gauge {
    /// Sets the value.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let gauge = MeterRegistry::default().gauge("pool.active", Tags::none())?;
    /// gauge.set(3.0);
    /// gauge.set(2.0);
    /// assert_eq!(gauge.value(), 2.0);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn set(&self, value: f64) {
        self.bits.store(value.to_bits(), Ordering::Relaxed);
    }

    /// Returns the value last set, or `0.0`.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let gauge = MeterRegistry::default().gauge("pool.idle", Tags::none())?;
    /// assert_eq!(gauge.value(), 0.0);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn value(&self) -> f64 {
        f64::from_bits(self.bits.load(Ordering::Relaxed))
    }
}

/// The shared state of a timer. Durations are kept in nanoseconds.
#[derive(Debug)]
struct TimerCore {
    count: AtomicU64,
    total: AtomicU64,
    max: AtomicU64,
    /// The bucket bounds in seconds, ascending.
    bounds: Arc<[f64]>,
    /// The bucket bounds in nanoseconds, so that a value is compared without rounding.
    bound_nanos: Arc<[u64]>,
    /// One count per bound plus the last one for values above every bound. Not cumulative.
    buckets: Box<[AtomicU64]>,
}

/// Measures how long something takes: the number of events, their total and maximum time, and a
/// histogram of the times in buckets.
///
/// Clones share the state. Updates are atomic and never take a lock.
///
/// ```
/// use std::time::Duration;
/// use oxbloom_observability::{MeterRegistry, Tags};
///
/// let registry = MeterRegistry::default();
/// let timer = registry.timer("report.build", Tags::none())?;
/// timer.record(Duration::from_millis(30));
/// timer.record(Duration::from_millis(70));
/// assert_eq!(timer.count(), 2);
/// assert_eq!(timer.total(), Duration::from_millis(100));
/// assert_eq!(timer.max(), Duration::from_millis(70));
/// # Ok::<(), oxbloom_observability::MeterError>(())
/// ```
#[derive(Debug, Clone)]
pub struct Timer {
    core: Arc<TimerCore>,
}

impl Timer {
    /// Creates a timer with the given bucket bounds in seconds and in nanoseconds.
    pub(crate) fn new(bounds: Arc<[f64]>, bound_nanos: Arc<[u64]>) -> Timer {
        let buckets = (0..=bounds.len()).map(|_| AtomicU64::new(0)).collect();
        Timer {
            core: Arc::new(TimerCore {
                count: AtomicU64::new(0),
                total: AtomicU64::new(0),
                max: AtomicU64::new(0),
                bounds,
                bound_nanos,
                buckets,
            }),
        }
    }

    /// Records one event that took `duration`. A value equal to a bucket bound goes into that
    /// bucket.
    ///
    /// ```
    /// use std::time::Duration;
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let timer = MeterRegistry::default().timer("db.query", Tags::none())?;
    /// timer.record(Duration::from_millis(5));
    /// assert_eq!(timer.buckets()[0], (0.005, 1));
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn record(&self, duration: Duration) {
        let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        let core = &*self.core;
        let index = core.bound_nanos.partition_point(|&bound| bound < nanos);
        core.buckets[index].fetch_add(1, Ordering::Relaxed);
        core.count.fetch_add(1, Ordering::Relaxed);
        // The total saturates instead of wrapping, which would only matter after 584 years.
        let _ = core
            .total
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |total| {
                Some(total.saturating_add(nanos))
            });
        core.max.fetch_max(nanos, Ordering::Relaxed);
    }

    /// Starts a measurement that is recorded when the returned guard drops, also when the guard
    /// drops because a future was cancelled or a thread panicked.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let timer = MeterRegistry::default().timer("cache.load", Tags::none())?;
    /// {
    ///     let _guard = timer.start();
    ///     // The measured work runs here.
    /// }
    /// assert_eq!(timer.count(), 1);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    #[must_use = "the time is recorded when the guard drops, so dropping it at once measures nothing"]
    pub fn start(&self) -> TimerGuard {
        TimerGuard {
            timer: self.clone(),
            started: Instant::now(),
        }
    }

    /// Returns the number of recorded events.
    ///
    /// ```
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let timer = MeterRegistry::default().timer("cache.miss", Tags::none())?;
    /// assert_eq!(timer.count(), 0);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn count(&self) -> u64 {
        self.core.count.load(Ordering::Relaxed)
    }

    /// Returns the sum of all recorded durations.
    ///
    /// ```
    /// use std::time::Duration;
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let timer = MeterRegistry::default().timer("io.wait", Tags::none())?;
    /// timer.record(Duration::from_secs(1));
    /// timer.record(Duration::from_secs(2));
    /// assert_eq!(timer.total(), Duration::from_secs(3));
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn total(&self) -> Duration {
        Duration::from_nanos(self.core.total.load(Ordering::Relaxed))
    }

    /// Returns the longest recorded duration, or zero when nothing was recorded.
    ///
    /// ```
    /// use std::time::Duration;
    /// use oxbloom_observability::{MeterRegistry, Tags};
    ///
    /// let timer = MeterRegistry::default().timer("io.read", Tags::none())?;
    /// timer.record(Duration::from_millis(4));
    /// timer.record(Duration::from_millis(9));
    /// assert_eq!(timer.max(), Duration::from_millis(9));
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn max(&self) -> Duration {
        Duration::from_nanos(self.core.max.load(Ordering::Relaxed))
    }

    /// Returns the cumulative bucket counts as pairs of an upper bound in seconds and the number
    /// of events at or below it. The last pair has the bound `f64::INFINITY` and counts every
    /// event.
    ///
    /// ```
    /// use std::time::Duration;
    /// use oxbloom_observability::{Limits, MeterRegistry, Tags};
    ///
    /// let registry = MeterRegistry::with_limits(Limits {
    ///     buckets: vec![0.1, 1.0],
    ///     ..Limits::default()
    /// });
    /// let timer = registry.timer("render", Tags::none())?;
    /// timer.record(Duration::from_millis(50));
    /// timer.record(Duration::from_millis(500));
    /// timer.record(Duration::from_secs(5));
    /// assert_eq!(timer.buckets(), [(0.1, 1), (1.0, 2), (f64::INFINITY, 3)]);
    /// # Ok::<(), oxbloom_observability::MeterError>(())
    /// ```
    pub fn buckets(&self) -> Vec<(f64, u64)> {
        let core = &*self.core;
        let mut running = 0u64;
        core.bounds
            .iter()
            .copied()
            .chain(std::iter::once(f64::INFINITY))
            .zip(core.buckets.iter())
            .map(|(bound, count)| {
                running = running.saturating_add(count.load(Ordering::Relaxed));
                (bound, running)
            })
            .collect()
    }
}

/// A running measurement of a [`Timer`], recorded when the guard drops.
///
/// ```
/// use oxbloom_observability::{MeterRegistry, Tags};
///
/// let timer = MeterRegistry::default().timer("task.run", Tags::none())?;
/// let guard = timer.start();
/// drop(guard);
/// assert_eq!(timer.count(), 1);
/// # Ok::<(), oxbloom_observability::MeterError>(())
/// ```
#[derive(Debug)]
pub struct TimerGuard {
    timer: Timer,
    started: Instant,
}

impl Drop for TimerGuard {
    fn drop(&mut self) {
        self.timer.record(self.started.elapsed());
    }
}
