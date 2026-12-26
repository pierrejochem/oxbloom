//! The meters of the jobs of a [`ListenerContainer`](super::ListenerContainer). Without the
//! feature `metrics`, or without a registry, recording does nothing.

use std::time::Duration;

#[cfg(feature = "metrics")]
use oxbloom_observability::{MeterRegistry, Tags};

/// Counts the jobs, tags `queue` and `outcome`.
#[cfg(feature = "metrics")]
const JOBS: &str = "oxbloom.jobs";
/// Times the runs of the jobs, tag `queue`.
#[cfg(feature = "metrics")]
const DURATION: &str = "oxbloom.jobs.duration";

/// What became of a delivered job.
#[derive(Clone, Copy)]
pub(super) enum Outcome {
    Success,
    /// It is on a wait queue.
    Retry,
    /// Its last run failed.
    Dead,
    /// Its body is not a job.
    Invalid,
}

/// Where the meters go.
#[derive(Clone, Default)]
pub(super) struct Meters {
    #[cfg(feature = "metrics")]
    registry: Option<std::sync::Arc<MeterRegistry>>,
}

#[cfg(feature = "metrics")]
impl Meters {
    pub(super) fn new(registry: Option<std::sync::Arc<MeterRegistry>>) -> Self {
        Self { registry }
    }

    pub(super) fn ran(&self, queue: &str, took: Duration) {
        // A meter error is ignored: the registry reports its limits itself.
        if let Some(registry) = &self.registry
            && let Ok(timer) = registry.timer(DURATION, Tags::of([("queue", queue)]))
        {
            timer.record(took);
        }
    }

    pub(super) fn settled(&self, queue: &str, outcome: Outcome) {
        let outcome = match outcome {
            Outcome::Success => "success",
            Outcome::Retry => "retry",
            Outcome::Dead => "dead",
            Outcome::Invalid => "invalid",
        };
        let tags = Tags::of([("queue", queue), ("outcome", outcome)]);
        if let Some(registry) = &self.registry
            && let Ok(counter) = registry.counter(JOBS, tags)
        {
            counter.increment();
        }
    }
}

#[cfg(not(feature = "metrics"))]
impl Meters {
    pub(super) fn ran(&self, _queue: &str, _took: Duration) {}

    pub(super) fn settled(&self, _queue: &str, _outcome: Outcome) {}
}
