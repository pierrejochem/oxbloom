//! [`ListenerContainer`], which prepares the topics and runs the consumers of the listeners.

use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use super::consumer::Member;
use super::listener::Handler;
use super::topics::{check_name, dead_letter_topic, prepare};
use super::{KafkaError, KafkaSettings, KafkaTemplate, Listener, TlsMaterial};

/// The tracing target of every event of the container.
pub(super) const TARGET: &str = "oxbloom::kafka";

/// The pause before the first attempt to prepare the topics or to build a consumer again. It
/// doubles up to [`MAX_DELAY`].
pub(super) const FIRST_DELAY: Duration = Duration::from_millis(200);
pub(super) const MAX_DELAY: Duration = Duration::from_secs(30);

/// What is added to now instead of a configured time that is too large for it: thirty years.
pub(super) const FAR_FUTURE: Duration = Duration::from_secs(60 * 60 * 24 * 365 * 30);

/// Runs [`Listener`]s as consumers of the group `kafka.group-id`.
///
/// Each listener has as many consumers as its [`concurrency`](Listener::concurrency). A
/// consumer is an OS thread that runs one handler at a time, on the Tokio runtime that
/// [`start`](Self::start) was called in. The records of a partition run in order, and an offset
/// is committed only after its handler returned `Ok` or the record is in the dead-letter topic;
/// [`Listener::new`] tells what happens to a record that fails. While a handler runs or a record
/// waits for its next run, however long, the consumer stays in the group.
///
/// When a partition moves to another consumer, its running handler is waited for, up to
/// `kafka.shutdown-timeout`. After that the handler is left to finish, its result is ignored and
/// its record runs again on the other consumer. A new group starts at the earliest record.
///
/// `librdkafka` connects again after a lost connection. A consumer that ends with a fatal error
/// is replaced, after pauses that grow from 200 ms to 30 s. It leaves the group first, so its
/// partitions need not wait for a time limit when the cluster answers. Its idle client stays in
/// memory until the process ends, because `librdkafka` cannot close it.
///
/// Dropping the container ends the consumers without waiting and aborts the handlers. Events use
/// the target `oxbloom::kafka`; neither they nor the `Debug` output contain a password or a part
/// of a record.
///
/// # Examples
///
/// ```no_run
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use oxbloom_config::Config;
/// use oxbloom_messaging::kafka::{KafkaSettings, Listener, ListenerContainer, TlsMaterial};
///
/// let config = Config::from_str(
///     "[kafka]\nbootstrap-servers = \"localhost:9092\"\ngroup-id = \"shop\"",
/// )?;
/// let settings = KafkaSettings::from_config(&config)?;
/// let listener = Listener::new("Orders::on_order", "orders", |record| async move {
///     println!("an order of {} bytes", record.body().len());
///     Ok(())
/// });
/// let container = ListenerContainer::new(settings, TlsMaterial::default(), vec![listener])?;
/// container.start().await?;
/// // The application runs; its records are handled in the background.
/// container.stop().await;
/// # Ok(())
/// # }
/// ```
pub struct ListenerContainer {
    shared: Arc<Shared>,
    /// Set by the first successful start.
    running: tokio::sync::Mutex<Option<Running>>,
}

struct Running {
    /// Closed when every consumer has ended.
    ended: mpsc::Receiver<()>,
    /// Starts the consumers in the background, without `connect-on-startup`.
    _starter: JoinSet<()>,
}

/// The listener of one consumer, and whether that consumer has joined the group.
type Seat = (Arc<Subscription>, Arc<AtomicBool>);

/// What the container and its consumers share.
pub(super) struct Shared {
    pub(super) settings: KafkaSettings,
    pub(super) tls: TlsMaterial,
    /// Publishes the dead-letter copies. It connects with the first one.
    pub(super) dead_letters: KafkaTemplate,
    members: Vec<Seat>,
    /// The deadline of `stop`, once it was called.
    stopping: watch::Sender<Option<Instant>>,
    pub(super) max_poll_interval: OnceLock<Duration>,
}

/// A listener with a checked topic.
pub(super) struct Subscription {
    pub(super) name: String,
    pub(super) topic: String,
    /// The dead-letter topic, unless `topic` is one.
    pub(super) dead_letters: Option<String>,
    pub(super) handler: Handler,
}

impl ListenerContainer {
    /// A container for `listeners` on the cluster of `settings`. It does not connect yet.
    ///
    /// `tls` is the material of `settings.ssl_bundle`, which the caller resolves.
    ///
    /// # Errors
    ///
    /// - [`KafkaError::DuplicateTopic`] when two listeners are on the same topic.
    /// - [`KafkaError::NoGroup`] when there are listeners and no `settings.group_id`.
    /// - [`KafkaError::InvalidTopic`] for a topic name that Kafka does not take: other
    ///   characters than ASCII letters, digits, `.`, `_` and `-`, or more than 249 of them,
    ///   counted with the `.dlq` of the dead-letter topic.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::kafka::{
    ///     KafkaError, KafkaSettings, Listener, ListenerContainer, TlsMaterial,
    /// };
    ///
    /// let config = Config::from_str("[kafka]\nbootstrap-servers = \"a:9092\"\ngroup-id = \"shop\"")?;
    /// let settings = KafkaSettings::from_config(&config)?;
    /// let listener = |name: &str| Listener::new(name, "orders", |_| async { Ok(()) });
    /// let listeners = vec![listener("first"), listener("second")];
    /// let result = ListenerContainer::new(settings, TlsMaterial::default(), listeners);
    /// assert_eq!(result.unwrap_err(), KafkaError::DuplicateTopic);
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn new(
        settings: KafkaSettings,
        tls: TlsMaterial,
        listeners: Vec<Listener>,
    ) -> Result<Self, KafkaError> {
        let mut topics = HashSet::new();
        if !listeners
            .iter()
            .all(|listener| topics.insert(&listener.topic))
        {
            return Err(KafkaError::DuplicateTopic);
        }
        if !listeners.is_empty() && settings.group_id.is_none() {
            return Err(KafkaError::NoGroup);
        }
        for listener in &listeners {
            check_name(&listener.topic)?;
        }
        let mut members = Vec::new();
        for listener in listeners {
            let subscription = Arc::new(Subscription {
                name: listener.name,
                dead_letters: dead_letter_topic(&listener.topic),
                topic: listener.topic,
                handler: listener.handler,
            });
            for _ in 0..listener.concurrency {
                members.push((subscription.clone(), Arc::default()));
            }
        }
        Ok(Self {
            shared: Arc::new(Shared::new(settings, tls, members)),
            running: tokio::sync::Mutex::default(),
        })
    }

    /// The longest time between two polls of a consumer before the group gives it up, and the
    /// limit of its session. For the tests; the brokers take no session below 6 seconds.
    #[doc(hidden)]
    #[must_use]
    pub fn with_max_poll_interval(self, interval: Duration) -> Self {
        let _ = self.shared.max_poll_interval.set(interval);
        self
    }

    /// Creates the missing topics of the listeners, so that records can be published to them
    /// before [`start`](Self::start), which creates them as well. It does nothing when
    /// `kafka.declare` is false.
    ///
    /// For each listener these are its topic and the dead-letter topic `<topic>.dlq`, with one
    /// partition and the default replication of the cluster. The dead-letter topic keeps its
    /// records without a limit of time or size, and takes records 64 KiB larger than the topic
    /// does. When only the dead-letter topic has a listener and the topic does not exist, the
    /// cluster's default size applies. A topic that exists is not changed.
    ///
    /// Each answer of the cluster is limited by `connect-timeout`.
    ///
    /// # Errors
    ///
    /// - [`KafkaError::Topic`] when a topic cannot be looked up or created, as without the
    ///   permission. The log has the topic and the error code.
    /// - The errors of [`check_connection`](super::check_connection) when it cannot connect.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::kafka::{KafkaError, KafkaTemplate, ListenerContainer};
    /// # async fn run(
    /// #     container: &ListenerContainer,
    /// #     template: &KafkaTemplate,
    /// # ) -> Result<(), KafkaError> {
    /// container.declare().await?;
    /// // Nothing consumes yet; the record waits in the topic.
    /// template.publish("orders", &42).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn declare(&self) -> Result<(), KafkaError> {
        if !self.shared.settings.declare || self.shared.members.is_empty() {
            return Ok(());
        }
        self.shared.prepare().await
    }

    /// Starts to consume. Call it inside a Tokio runtime with the time driver; the handlers
    /// run there.
    ///
    /// With `kafka.connect-on-startup` it returns after the topics are there. The consumers then
    /// join the group, which can take some seconds; [`is_subscribed`](Self::is_subscribed) tells
    /// when they have. Otherwise it returns at once; failures are then logged and tried again.
    ///
    /// It does nothing while the container runs, after [`stop`](Self::stop), and without
    /// listeners.
    ///
    /// # Errors
    ///
    /// - Only with `kafka.connect-on-startup`: the errors of [`declare`](Self::declare), and
    ///   [`KafkaError::Topic`] when a topic or its dead-letter topic is missing and
    ///   `kafka.declare` is false. It can then be called again.
    /// - [`KafkaError::Subscribe`] when the system gives no thread for a consumer. The container
    ///   is then stopped.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::kafka::{KafkaError, ListenerContainer};
    /// # async fn run(container: &ListenerContainer) -> Result<(), KafkaError> {
    /// container.start().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn start(&self) -> Result<(), KafkaError> {
        let shared = &self.shared;
        let mut running = self.running.lock().await;
        if running.is_some() || shared.stops() || shared.members.is_empty() {
            return Ok(());
        }
        let (alive, ended) = mpsc::channel(1);
        let mut starter = JoinSet::new();
        if shared.settings.connect_on_startup {
            tokio::select! {
                biased;
                () = shared.stopped() => return Ok(()),
                prepared = shared.prepare() => prepared?,
            }
            shared.spawn_consumers(&alive)?;
        } else {
            starter.spawn(start_later(shared.clone(), alive));
        }
        *running = Some(Running {
            ended,
            _starter: starter,
        });
        Ok(())
    }

    /// Stops to consume, for good. It starts no new handler, waits up to
    /// `kafka.shutdown-timeout` for the running ones, commits what is done and leaves the group.
    /// The handlers that still run then are aborted, and their records come again. So do the
    /// records that wait for their next run.
    ///
    /// It returns within `kafka.shutdown-timeout`, also when the cluster does not answer; the
    /// consumers then end in the background. A second call waits for the first.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::kafka::ListenerContainer;
    /// # async fn run(container: &ListenerContainer) {
    /// container.stop().await;
    /// assert!(!container.is_subscribed());
    /// # }
    /// ```
    pub async fn stop(&self) {
        let now = Instant::now();
        let deadline = now
            .checked_add(self.shared.settings.shutdown_timeout)
            .unwrap_or_else(|| now + FAR_FUTURE);
        self.shared.stop_by(deadline);
        // A `start` that holds the lock gives up now. Held to the end, the lock makes another
        // `stop` wait as well.
        let mut running = self.running.lock().await;
        let Some(running) = running.as_mut() else {
            return;
        };
        let deadline = self.shared.stop_deadline().unwrap_or(deadline);
        let left = || deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left(), running.ended.recv()).await {
            Ok(_) => tracing::info!(target: TARGET, "Kafka listeners stopped"),
            Err(_) => tracing::warn!(
                target: TARGET,
                "Kafka listeners are still leaving the group at the end of the shutdown timeout"
            ),
        }
        // Without time left it goes on in the background.
        let _ = tokio::time::timeout(left(), self.shared.dead_letters.close()).await;
    }

    /// Whether every consumer has joined the group, as far as this side knows. False before
    /// the start, after the stop, and while a consumer gives up partitions in a rebalance; true
    /// without listeners. A consumer without a partition counts as joined.
    ///
    /// A lost cluster is noticed when the session of the group ends, after 45 seconds, and by a
    /// consumer without a partition not at all. Ask the cluster as well to know that it is
    /// reachable, as [`check_connection`](super::check_connection) does.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::kafka::{KafkaSettings, Listener, ListenerContainer, TlsMaterial};
    ///
    /// let config = Config::from_str("[kafka]\nbootstrap-servers = \"a:9092\"\ngroup-id = \"shop\"")?;
    /// let settings = KafkaSettings::from_config(&config)?;
    /// let listener = Listener::new("Orders::on_order", "orders", |_| async { Ok(()) });
    /// let container = ListenerContainer::new(settings, TlsMaterial::default(), vec![listener])?;
    /// assert!(!container.is_subscribed());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn is_subscribed(&self) -> bool {
        let members = &self.shared.members;
        let joined = |(_, joined): &Seat| joined.load(Ordering::SeqCst);
        members.is_empty() || (!self.shared.stops() && members.iter().all(joined))
    }
}

impl Drop for ListenerContainer {
    fn drop(&mut self) {
        self.shared.stop_by(Instant::now());
    }
}

impl fmt::Debug for ListenerContainer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ListenerContainer")
            .field("consumers", &self.shared.members.len())
            .field("subscribed", &self.is_subscribed())
            .finish_non_exhaustive()
    }
}

impl Shared {
    pub(super) fn new(settings: KafkaSettings, tls: TlsMaterial, members: Vec<Seat>) -> Self {
        Self {
            dead_letters: KafkaTemplate::for_dead_letters(settings.clone(), tls.clone()),
            settings,
            tls,
            members,
            stopping: watch::Sender::new(None),
            max_poll_interval: OnceLock::new(),
        }
    }

    pub(super) fn stops(&self) -> bool {
        self.stop_deadline().is_some()
    }

    /// The deadline of `stop`, once it was called.
    pub(super) fn stop_deadline(&self) -> Option<Instant> {
        *self.stopping.borrow()
    }

    /// Tells the consumers to end by `deadline`, or earlier when they were told so before.
    fn stop_by(&self, deadline: Instant) {
        self.stopping.send_modify(|stopping| {
            *stopping = Some(stopping.map_or(deadline, |earlier| earlier.min(deadline)));
        });
    }

    /// Returns when `stop` was called.
    async fn stopped(&self) {
        // The sender is a field of `self`, so the channel is open.
        let _ = self.stopping.subscribe().wait_for(Option::is_some).await;
    }

    /// Checks or creates the topics, see [`prepare`].
    async fn prepare(self: &Arc<Self>) -> Result<(), KafkaError> {
        let shared = self.clone();
        let runtime = Handle::current();
        // Creating a client, asking and destroying it all block.
        let prepared = tokio::task::spawn_blocking(move || {
            let mut topics: Vec<_> = shared
                .members
                .iter()
                .map(|(s, _)| s.topic.as_str())
                .collect();
            // The consumers of a listener are neighbours.
            topics.dedup();
            prepare(&shared.settings, &shared.tls, &topics, &runtime)
        });
        prepared.await.unwrap_or(Err(KafkaError::Topic))
    }

    /// Starts the thread of every consumer. Each holds a clone of `alive` until it ends.
    fn spawn_consumers(self: &Arc<Self>, alive: &mpsc::Sender<()>) -> Result<(), KafkaError> {
        for (subscription, joined) in &self.members {
            let member = Member::new(
                self.clone(),
                subscription.clone(),
                joined.clone(),
                Handle::current(),
            );
            let alive = alive.clone();
            let spawned = std::thread::Builder::new()
                .name("oxbloom-kafka".to_owned())
                .spawn(move || {
                    member.run();
                    drop(alive);
                });
            if spawned.is_err() {
                tracing::error!(
                    target: TARGET,
                    "the system gives no thread for a Kafka consumer; the listeners stop"
                );
                self.stop_by(Instant::now());
                return Err(KafkaError::Subscribe);
            }
        }
        Ok(())
    }
}

/// Prepares the topics until it succeeds, then starts the consumers.
async fn start_later(shared: Arc<Shared>, alive: mpsc::Sender<()>) {
    let mut delay = FIRST_DELAY;
    loop {
        let prepared = tokio::select! {
            biased;
            () = shared.stopped() => return,
            prepared = shared.prepare() => prepared,
        };
        let Err(error) = prepared else {
            // A failure is logged and ends the container.
            let _ = shared.spawn_consumers(&alive);
            return;
        };
        tracing::warn!(
            target: TARGET,
            error = %error,
            "Kafka listeners are not started; trying again"
        );
        tokio::select! {
            biased;
            () = shared.stopped() => return,
            () = tokio::time::sleep(delay) => {}
        }
        delay = (delay * 2).min(MAX_DELAY);
    }
}
