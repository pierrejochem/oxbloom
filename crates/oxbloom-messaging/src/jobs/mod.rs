//! Typed background jobs on AMQP: a job is a value of a type that implements [`Job`],
//! [`Jobs`] enqueues it, and a [`Listener::job`](crate::amqp::Listener::job) runs it, again
//! after a delay when it fails.

mod enqueue;
pub(crate) mod retry;

use serde::Serialize;
use serde::de::DeserializeOwned;

pub use crate::amqp::declare::wait_queue_name;
pub use enqueue::Jobs;
pub use oxbloom_macros::Job;

/// A background job: a serializable value with the queue it goes to and the number of times
/// it may run.
///
/// Derive it with `#[derive(Job)]` and `#[job(queue = "..", attempts = N)]`, or implement it
/// by hand when the queue name is only known at run time. Use one job type per queue. `T`
/// also needs `Send`, `Sync` and `'static`.
///
/// # Examples
///
/// Derived:
///
/// ```
/// use oxbloom_messaging::jobs::Job;
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Serialize, Deserialize, Job)]
/// #[job(queue = "mail")]
/// struct SendWelcomeMail {
///     user_id: u64,
/// }
///
/// assert_eq!(SendWelcomeMail::queue(), "mail");
/// assert_eq!(SendWelcomeMail::attempts(), 5);
/// ```
///
/// By hand:
///
/// ```
/// use oxbloom_messaging::jobs::Job;
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Serialize, Deserialize)]
/// struct Cleanup;
///
/// impl Job for Cleanup {
///     fn queue() -> String {
///         // Set once per deployment, so every process of it gives the same name.
///         let env = std::env::var("DEPLOY_ENV").unwrap_or_else(|_| "dev".into());
///         format!("cleanup-{env}")
///     }
/// }
///
/// assert!(Cleanup::queue().starts_with("cleanup-"));
/// ```
pub trait Job: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// The queue of the job. It must not end in `.dlq`.
    ///
    /// It must return the same name on every call, in every process of the application and
    /// after a restart: the producers publish to it and the workers subscribe to it.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::jobs::Job;
    /// use serde::{Deserialize, Serialize};
    ///
    /// #[derive(Serialize, Deserialize, Job)]
    /// #[job(queue = "mail")]
    /// struct SendWelcomeMail;
    ///
    /// assert_eq!(SendWelcomeMail::queue(), "mail");
    /// ```
    fn queue() -> String;

    /// All runs of a job, the first included, at least 1. Default 5.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::jobs::Job;
    /// use serde::{Deserialize, Serialize};
    ///
    /// #[derive(Serialize, Deserialize, Job)]
    /// #[job(queue = "mail", attempts = 3)]
    /// struct SendWelcomeMail;
    ///
    /// assert_eq!(SendWelcomeMail::attempts(), 3);
    /// ```
    fn attempts() -> u32 {
        5
    }
}

/// Which run of a job this is. A job handler may take it after the job.
///
/// # Examples
///
/// ```
/// use oxbloom_messaging::jobs::JobContext;
///
/// fn is_last_run(context: JobContext) -> bool {
///     context.attempt() >= context.attempts()
/// }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct JobContext {
    attempt: u32,
    attempts: u32,
}

impl JobContext {
    pub(crate) fn new(attempt: u32, attempts: u32) -> Self {
        Self { attempt, attempts }
    }

    /// The number of this run, from 1.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::jobs::JobContext;
    ///
    /// fn is_retry(context: JobContext) -> bool {
    ///     context.attempt() > 1
    /// }
    /// ```
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The most runs the job gets, [`Job::attempts`] of its type.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::jobs::JobContext;
    ///
    /// fn runs_left(context: JobContext) -> u32 {
    ///     context.attempts().saturating_sub(context.attempt())
    /// }
    /// ```
    pub fn attempts(&self) -> u32 {
        self.attempts
    }
}

#[cfg(test)]
mod tests {
    use super::JobContext;

    #[test]
    fn context_gives_the_attempt_and_the_attempts() {
        let context = JobContext::new(2, 5);
        assert_eq!((context.attempt(), context.attempts()), (2, 5));
    }
}
