//! [`Jobs`], which puts jobs on their queues.

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use super::Job;
use crate::amqp::connection::connect;
use crate::amqp::declare::{Topology, declare};
use crate::amqp::{AmqpError, AmqpSettings, RabbitTemplate, TlsMaterial};

/// Enqueues jobs: each goes to the queue of its type as persistent JSON.
///
/// With `amqp.declare`, the first [`enqueue`](Self::enqueue) of a job type declares its queues:
/// `<queue>.dlq`, `<queue>` and, for each distinct retry delay, `<queue>.retry.<milliseconds>`.
///
/// # Examples
///
/// ```no_run
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use std::sync::Arc;
///
/// use oxbloom_config::Config;
/// use oxbloom_messaging::amqp::{AmqpSettings, RabbitTemplate, TlsMaterial};
/// use oxbloom_messaging::jobs::{Job, Jobs};
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Serialize, Deserialize, Job)]
/// #[job(queue = "mail")]
/// struct SendWelcomeMail {
///     user_id: u64,
/// }
///
/// let config = Config::from_str("[amqp]\nurl = \"amqp://localhost\"")?;
/// let settings = AmqpSettings::from_config(&config)?;
/// let template = Arc::new(RabbitTemplate::new(settings.clone(), TlsMaterial::default()));
/// let jobs = Jobs::new(template, settings, TlsMaterial::default());
/// jobs.enqueue(&SendWelcomeMail { user_id: 7 }).await?;
/// # Ok(())
/// # }
/// ```
pub struct Jobs {
    template: Arc<RabbitTemplate>,
    settings: AmqpSettings,
    tls: TlsMaterial,
    /// The queues whose job type has been declared.
    declared: Mutex<HashSet<String>>,
}

impl Jobs {
    /// `Jobs` that publishes with `template`. It does not connect yet.
    ///
    /// `settings` and `tls` are for the declarations, which have a connection of their own, so
    /// give the broker of `template`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::amqp::{AmqpSettings, RabbitTemplate, TlsMaterial};
    /// use oxbloom_messaging::jobs::Jobs;
    ///
    /// let config = Config::from_str("[amqp]\nurl = \"amqp://app:hunter2@broker\"")?;
    /// let settings = AmqpSettings::from_config(&config)?;
    /// let template = Arc::new(RabbitTemplate::new(settings.clone(), TlsMaterial::default()));
    /// let jobs = Jobs::new(template, settings, TlsMaterial::default());
    /// assert!(!format!("{jobs:?}").contains("hunter2"));
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn new(template: Arc<RabbitTemplate>, settings: AmqpSettings, tls: TlsMaterial) -> Self {
        Self {
            template,
            settings,
            tls,
            declared: Mutex::default(),
        }
    }

    /// Puts `job` on the queue of its type and returns after the broker has confirmed it, with
    /// the guarantees of [`RabbitTemplate::publish`]: no retry and no buffer.
    ///
    /// With `amqp.declare`, the first call for a job type declares its queues before that, on a
    /// short connection, in which connecting and each declaration are limited by
    /// `connect-timeout`. Calls that run at the same time as that first one declare as well.
    ///
    /// # Errors
    ///
    /// - [`AmqpError::Declaration`], before anything connects, for an empty queue name, one
    ///   that ends in `.dlq`, one with which `<queue>.retry.<milliseconds>` or `<queue>.dlq`
    ///   is longer than 255 bytes, and a retry delay outside 1 to 4294967295 milliseconds.
    /// - [`AmqpError::Declaration`] when the broker refuses a queue, as it does for one that
    ///   exists with other arguments.
    /// - [`AmqpError::Unroutable`] when the queue is gone. The next call declares again.
    /// - The other errors of [`RabbitTemplate::publish`].
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::amqp::AmqpError;
    /// # use oxbloom_messaging::jobs::{Job, Jobs};
    /// # use serde::{Deserialize, Serialize};
    /// #[derive(Serialize, Deserialize, Job)]
    /// #[job(queue = "reports")]
    /// struct BuildReport {
    ///     month: u8,
    /// }
    ///
    /// async fn request(jobs: &Jobs) -> Result<(), AmqpError> {
    ///     jobs.enqueue(&BuildReport { month: 12 }).await
    /// }
    /// ```
    pub async fn enqueue<J: Job>(&self, job: &J) -> Result<(), AmqpError> {
        let queue = J::queue();
        // Also without declarations: the queues an operator makes have these names.
        let topology = Topology::job(&queue, &self.settings.retry_delays)?;
        if self.settings.declare && !self.declared().contains(&queue) {
            self.declare(&topology).await?;
            self.declared().insert(queue.clone());
        }
        let result = self.template.publish(&queue, job).await;
        if result == Err(AmqpError::Unroutable) {
            self.declared().remove(&queue);
        }
        result
    }

    async fn declare(&self, topology: &Topology) -> Result<(), AmqpError> {
        let limit = self.settings.connect_timeout;
        let connection = connect(&self.settings, &self.tls).await?;
        declare(&connection, std::iter::once(topology), limit).await?;
        // Everything is declared; a close that fails or hangs changes nothing about that.
        let _ = tokio::time::timeout(limit, connection.close(200, "OK".into())).await;
        Ok(())
    }

    fn declared(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.declared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for Jobs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Jobs").finish_non_exhaustive()
    }
}
