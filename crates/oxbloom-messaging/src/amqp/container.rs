//! [`ListenerContainer`], which consumes for the listeners and recovers their connection.

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_core::Stream;
use lapin::options::{
    BasicAckOptions, BasicConsumeOptions, BasicNackOptions, BasicQosOptions, QueueDeclareOptions,
};
use lapin::types::FieldTable;
use lapin::{Acker, Channel, Connection, Consumer};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::connection::connect;
use super::declare::{Topology, answer, declare, is_dead_letter_queue, wait_queue_name};
use super::listener::Handler;
use super::meters::{Meters, Outcome};
use super::{
    AmqpError, AmqpSettings, Delivery, HandlerError, Listener, RabbitTemplate, TlsMaterial,
};
use crate::jobs::retry::{attempt_of, delay_for};

/// The tracing target of every event of the container.
const TARGET: &str = "oxbloom::amqp";

/// The pause before the first attempt to connect again, or to publish a retry again. It doubles
/// up to [`MAX_DELAY`].
const FIRST_DELAY: Duration = Duration::from_millis(200);
const MAX_DELAY: Duration = Duration::from_secs(30);

/// The pause before a message goes back to its dead-letter queue, which delivers it again at
/// once.
const REQUEUE_DELAY: Duration = Duration::from_secs(1);

/// The stop deadline when `shutdown-timeout` is too large to add to now: thirty years.
const FAR_FUTURE: Duration = Duration::from_secs(60 * 60 * 24 * 365 * 30);

/// Runs [`Listener`]s: it declares their queues, consumes, and connects again when the
/// connection, a channel or a consumer is lost.
///
/// All listeners share one connection, and each has a channel. When one of them is lost, all of
/// them connect again, after pauses that grow from 200 ms to 30 s, until [`stop`](Self::stop).
/// Messages without an acknowledgement then come again; an acknowledgement for the old
/// connection is dropped.
///
/// With `amqp.declare`, a message whose handler fails goes to the queue `<queue>.dlq`. On a
/// queue whose name ends in `.dlq` it is put back after a second. Without `amqp.declare` the
/// broker's setup decides, and a queue without a dead-letter rule drops it. A `.dlq` queue is
/// then still given the message back. Redeliveries that the broker counts, as after a lost
/// connection, a crash or a shutdown, use up the queue's delivery limit (20 by default for a
/// quorum queue), and the broker then drops the message, unless the queue has a dead-letter
/// rule. A put-back by the listener did not count on RabbitMQ 4.4.2; other versions may
/// differ. Set `x-delivery-limit` of such a queue to -1.
///
/// A job of a [`Listener::job`] that fails with attempts left goes to a wait queue instead,
/// which gives it back after its delay. It is acknowledged only after the broker has confirmed
/// that. When that publish fails, the container keeps the job and its place among the
/// concurrent handlers, and publishes again after pauses that grow from 200 ms to 30 s, without
/// another run. After [`stop`](Self::stop) or a lost connection the job comes again with the
/// same attempt number. Without `amqp.declare` the wait queues must exist as
/// `<queue>.retry.<milliseconds>`, and a queue without a dead-letter rule drops a job after its
/// last attempt. The retries have a connection of their own, made for the first one.
///
/// Dropping the container aborts the handlers. Events use the target `oxbloom::amqp`; neither
/// they nor the `Debug` output contain the URL or a message.
///
/// # Examples
///
/// ```no_run
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use oxbloom_config::Config;
/// use oxbloom_messaging::amqp::{AmqpSettings, Listener, ListenerContainer, TlsMaterial};
///
/// let config = Config::from_str("[amqp]\nurl = \"amqp://localhost\"")?;
/// let settings = AmqpSettings::from_config(&config)?;
/// let listener = Listener::new("Orders::on_order", "orders", |delivery| async move {
///     println!("an order of {} bytes", delivery.body().len());
///     Ok(())
/// });
/// let container = ListenerContainer::new(settings, TlsMaterial::default(), vec![listener])?;
/// container.start().await?;
/// assert!(container.is_subscribed());
/// container.stop().await;
/// # Ok(())
/// # }
/// ```
pub struct ListenerContainer {
    shared: Arc<Shared>,
    /// The supervisor while it runs. A set, because dropping it aborts the task.
    supervisor: tokio::sync::Mutex<JoinSet<()>>,
}

struct Shared {
    settings: AmqpSettings,
    tls: TlsMaterial,
    subscriptions: Vec<Arc<Subscription>>,
    subscribed: AtomicBool,
    /// The deadline of `stop`, once it was called.
    stopping: watch::Sender<Option<Instant>>,
    /// Publishes the retries of the jobs.
    retries: Arc<RabbitTemplate>,
    /// The handlers that run, also those of a lost connection. They hold no reference to this
    /// value, so dropping it aborts them.
    handlers: Mutex<JoinSet<()>>,
    /// Set by [`ListenerContainer::with_meters`].
    #[cfg(feature = "metrics")]
    meters: std::sync::OnceLock<Arc<oxbloom_observability::MeterRegistry>>,
}

/// A listener with checked names.
struct Subscription {
    name: String,
    topology: Topology,
    prefetch: u16,
    dead_letter_queue: bool,
    handler: Handler,
    /// One permit per handler that may run. It outlives a connection, so the limit also counts
    /// the handlers of a lost one.
    permits: Arc<Semaphore>,
    /// For a listener of jobs.
    retry: Option<Retry>,
}

/// How failed jobs run again.
struct Retry {
    /// The most runs of a job, at least 1.
    attempts: u32,
    /// Not empty when `attempts` is above 1.
    delays: Vec<Duration>,
    template: Arc<RabbitTemplate>,
}

/// What ends the wait of a job whose retry cannot be published.
struct Signals {
    /// The deadline of `stop`, once it was called.
    stopping: watch::Receiver<Option<Instant>>,
    /// Closed when the session that delivered the job ends; the broker then delivers it again.
    session: watch::Receiver<()>,
}

/// One connection with every listener subscribed.
struct Session {
    connection: Connection,
    /// Dropping a channel closes it, and handlers still acknowledge on it.
    _channels: Vec<Channel>,
    /// One task per listener, which ends when its consumer does.
    consumers: JoinSet<()>,
    /// Dropping it tells the handlers that their messages come again.
    _alive: watch::Sender<()>,
}

impl ListenerContainer {
    /// A container for `listeners` on the broker of `settings`. It does not connect yet.
    ///
    /// `tls` is the material of `settings.ssl_bundle`, which the caller resolves.
    ///
    /// # Errors
    ///
    /// - [`AmqpError::DuplicateQueue`] when two listeners are on the same queue.
    /// - [`AmqpError::Declaration`] for an empty queue or exchange name, and for a queue,
    ///   exchange or routing key longer than 255 bytes, `<queue>.dlq` included when it is
    ///   declared.
    /// - [`AmqpError::Declaration`] for a [`Listener::job`] whose queue name ends in `.dlq` or
    ///   gives a `<queue>.dlq` or `<queue>.retry.<milliseconds>` longer than 255 bytes, for a
    ///   retry delay outside 1 to 4294967295 milliseconds, and when jobs that are retried have
    ///   no retry delay.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::amqp::{
    ///     AmqpError, AmqpSettings, Listener, ListenerContainer, TlsMaterial,
    /// };
    ///
    /// let config = Config::from_str("[amqp]\nurl = \"amqp://localhost\"")?;
    /// let settings = AmqpSettings::from_config(&config)?;
    /// let listener = |name: &str| Listener::new(name, "orders", |_| async { Ok(()) });
    /// let listeners = vec![listener("first"), listener("second")];
    /// let result = ListenerContainer::new(settings, TlsMaterial::default(), listeners);
    /// assert_eq!(result.unwrap_err(), AmqpError::DuplicateQueue);
    /// # Ok::<(), oxbloom_config::ConfigError>(())
    /// ```
    pub fn new(
        settings: AmqpSettings,
        tls: TlsMaterial,
        listeners: Vec<Listener>,
    ) -> Result<Self, AmqpError> {
        let mut queues = HashSet::new();
        if !listeners
            .iter()
            .all(|listener| queues.insert(&listener.queue))
        {
            return Err(AmqpError::DuplicateQueue);
        }
        let retries = Arc::new(RabbitTemplate::new(settings.clone(), tls.clone()));
        let subscriptions = listeners
            .into_iter()
            .map(|listener| {
                // `Listener` keeps the concurrency within `u16`.
                let concurrency = u16::try_from(listener.concurrency).unwrap_or(u16::MAX);
                Ok(Arc::new(Subscription {
                    topology: Topology::new(&listener, settings.declare, &settings.retry_delays)?,
                    prefetch: settings.prefetch.max(concurrency),
                    dead_letter_queue: is_dead_letter_queue(&listener.queue),
                    permits: Arc::new(Semaphore::new(usize::from(concurrency))),
                    retry: listener.retry.map(|attempts| Retry {
                        attempts,
                        delays: settings.retry_delays.clone(),
                        template: retries.clone(),
                    }),
                    name: listener.name,
                    handler: listener.handler,
                }))
            })
            .collect::<Result<_, AmqpError>>()?;
        Ok(Self {
            shared: Arc::new(Shared {
                settings,
                tls,
                subscriptions,
                subscribed: AtomicBool::new(false),
                stopping: watch::Sender::new(None),
                retries,
                handlers: Mutex::default(),
                #[cfg(feature = "metrics")]
                meters: std::sync::OnceLock::new(),
            }),
            supervisor: tokio::sync::Mutex::default(),
        })
    }

    /// Records the jobs of the [`Listener::job`] listeners in `meters`: the counter
    /// `oxbloom.jobs` with the tags `queue` and `outcome`, and the timer
    /// `oxbloom.jobs.duration` with the tag `queue`, which times each run of a job.
    ///
    /// The outcomes are `success`; `retry`, a failed run whose job is on a wait queue; `dead`,
    /// a failed last run; and `invalid`, a body that is not a job, for which nothing runs.
    /// The counts are of handled deliveries, not of jobs. A delivery that is abandoned, as at a
    /// stop, is not counted. A job whose acknowledgement is lost, as with a lost connection,
    /// comes again and can count twice. Other listeners record nothing. No tag holds a part of
    /// a message, and a meter that the registry refuses is left out.
    ///
    /// Call it before [`start`](Self::start). The first registry stays.
    ///
    /// Available with the cargo feature `metrics`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::amqp::{AmqpSettings, ListenerContainer, TlsMaterial};
    /// use oxbloom_observability::MeterRegistry;
    ///
    /// let config = Config::from_str("[amqp]\nurl = \"amqp://localhost\"")?;
    /// let settings = AmqpSettings::from_config(&config)?;
    /// let registry = Arc::new(MeterRegistry::default());
    /// let container = ListenerContainer::new(settings, TlsMaterial::default(), Vec::new())?
    ///     .with_meters(registry.clone());
    /// assert!(container.is_subscribed());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[cfg(feature = "metrics")]
    #[must_use]
    pub fn with_meters(self, meters: Arc<oxbloom_observability::MeterRegistry>) -> Self {
        let _ = self.shared.meters.set(meters);
        self
    }

    /// Declares the queues, exchanges and bindings of the listeners on a connection of its own,
    /// so that messages can be published to them before [`start`](Self::start), which declares
    /// them as well. It does nothing when `amqp.declare` is false.
    ///
    /// Connecting and each declaration are limited by `connect-timeout`.
    ///
    /// # Errors
    ///
    /// - [`AmqpError::Declaration`] when the broker refuses one, as it does for a queue or
    ///   exchange that exists with other arguments.
    /// - [`AmqpError::Timeout`] when the broker does not answer in time.
    /// - The errors of [`check_connection`](super::check_connection) when it cannot connect.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::amqp::{AmqpError, ListenerContainer, RabbitTemplate};
    /// # async fn run(
    /// #     container: &ListenerContainer,
    /// #     template: &RabbitTemplate,
    /// # ) -> Result<(), AmqpError> {
    /// container.declare().await?;
    /// // Nothing consumes yet; the message waits on the queue.
    /// template.publish("orders", &42).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn declare(&self) -> Result<(), AmqpError> {
        let shared = &self.shared;
        if !shared.settings.declare || shared.subscriptions.is_empty() {
            return Ok(());
        }
        let connection = connect(&shared.settings, &shared.tls).await?;
        shared.declare_on(&connection).await?;
        // Everything is declared; a close that fails or hangs changes nothing about that.
        let close = connection.close(200, "OK".into());
        let _ = tokio::time::timeout(shared.settings.connect_timeout, close).await;
        Ok(())
    }

    /// Starts to consume.
    ///
    /// With `amqp.connect-on-startup` it returns after every listener is subscribed. Otherwise
    /// it returns at once; failures are then logged and tried again. Connecting, and each
    /// answer of the broker, is limited by `connect-timeout`.
    ///
    /// It does nothing while the container runs, after [`stop`](Self::stop), and without
    /// listeners. After an error it can be called again.
    ///
    /// # Errors
    ///
    /// Only with `amqp.connect-on-startup`: the errors of [`declare`](Self::declare), and
    /// [`AmqpError::Subscribe`] when a queue cannot be consumed from, as when it is missing and
    /// `amqp.declare` is false.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::amqp::{AmqpError, ListenerContainer};
    /// # async fn run(container: &ListenerContainer) -> Result<(), AmqpError> {
    /// container.start().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn start(&self) -> Result<(), AmqpError> {
        let shared = &self.shared;
        let mut supervisor = self.supervisor.lock().await;
        if !supervisor.is_empty() || shared.stops() || shared.subscriptions.is_empty() {
            return Ok(());
        }
        let session = if shared.settings.connect_on_startup {
            tokio::select! {
                biased;
                () = shared.stopped() => return Ok(()),
                session = shared.open() => Some(session?),
            }
        } else {
            None
        };
        supervisor.spawn(supervise(shared.clone(), session));
        Ok(())
    }

    /// Stops to consume, for good. It takes no new message, waits up to
    /// `amqp.shutdown-timeout` for the running handlers and their acknowledgements, aborts the
    /// rest and closes the connection. The broker delivers again what was not acknowledged. A
    /// failed job is still published for its retry, but not a second time when that fails.
    ///
    /// It returns within `amqp.shutdown-timeout`, also when the broker does not answer. A
    /// second call waits for the first. When the returned future is dropped, the handlers are
    /// aborted.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use oxbloom_messaging::amqp::ListenerContainer;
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
        self.shared.stopping.send_if_modified(|stopping| {
            let first = stopping.is_none();
            stopping.get_or_insert(deadline);
            first
        });
        // A `start` that holds the lock gives up now. Held to the end, the lock makes another
        // `stop` wait as well.
        let mut running = self.supervisor.lock().await;
        // Taken out, the supervisor is aborted when this future is dropped.
        let mut supervisor = std::mem::take(&mut *running);
        while supervisor.join_next().await.is_some() {}
    }

    /// Whether every listener is subscribed at this moment. False before the start, while the
    /// connection is lost and after the stop; true without listeners.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::amqp::{AmqpSettings, Listener, ListenerContainer, TlsMaterial};
    ///
    /// let config = Config::from_str("[amqp]\nurl = \"amqp://localhost\"")?;
    /// let settings = AmqpSettings::from_config(&config)?;
    /// let listener = Listener::new("Orders::on_order", "orders", |_| async { Ok(()) });
    /// let container = ListenerContainer::new(settings, TlsMaterial::default(), vec![listener])?;
    /// assert!(!container.is_subscribed());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn is_subscribed(&self) -> bool {
        let shared = &self.shared;
        shared.subscriptions.is_empty()
            || (shared.subscribed.load(Ordering::SeqCst) && !shared.stops())
    }
}

impl fmt::Debug for ListenerContainer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ListenerContainer")
            .field("listeners", &self.shared.subscriptions.len())
            .field("subscribed", &self.is_subscribed())
            .finish_non_exhaustive()
    }
}

impl Shared {
    /// The meters of the jobs.
    fn meters(&self) -> Meters {
        #[cfg(feature = "metrics")]
        return Meters::new(self.meters.get().cloned());
        #[cfg(not(feature = "metrics"))]
        Meters::default()
    }

    fn stops(&self) -> bool {
        self.stopping.borrow().is_some()
    }

    /// Returns when `stop` was called.
    async fn stopped(&self) {
        // The sender is a field of `self`, so the channel is open.
        let _ = self.stopping.subscribe().wait_for(Option::is_some).await;
    }

    async fn declare_on(&self, connection: &Connection) -> Result<(), AmqpError> {
        let topologies = self.subscriptions.iter().map(|s| &s.topology);
        declare(connection, topologies, self.settings.connect_timeout).await
    }

    /// Connects, declares and subscribes every listener.
    async fn open(self: &Arc<Self>) -> Result<Session, AmqpError> {
        let limit = self.settings.connect_timeout;
        let connection = connect(&self.settings, &self.tls).await?;
        if self.settings.declare {
            self.declare_on(&connection).await?;
        }
        let failed = AmqpError::Subscribe;
        // Every queue is checked before the first one is consumed from. A consumer receives
        // messages at once, and when a later listener then fails, they go back with a counted
        // redelivery: attempt after attempt, up to the delivery limit of the queue. A queue
        // that exists but may not be read is not noticed here, only by `basic_consume`.
        let mut channels = Vec::new();
        for subscription in &self.subscriptions {
            let channel = answer(limit, failed, connection.create_channel()).await?;
            let limited = channel.basic_qos(subscription.prefetch, BasicQosOptions::default());
            answer(limit, failed, limited).await?;
            let options = QueueDeclareOptions {
                passive: true,
                ..QueueDeclareOptions::default()
            };
            let queue = subscription.topology.queue.clone();
            let exists = channel.queue_declare(queue, options, FieldTable::default());
            answer(limit, failed, exists).await?;
            channels.push(channel);
        }
        let (alive, session) = watch::channel(());
        let mut subscribed = Vec::new();
        for (subscription, channel) in self.subscriptions.iter().zip(&channels) {
            let consumer = channel.basic_consume(
                subscription.topology.queue.clone(),
                "".into(),
                BasicConsumeOptions::default(),
                FieldTable::default(),
            );
            let consumer = answer(limit, failed, consumer).await?;
            subscribed.push(consume(
                self.clone(),
                subscription.clone(),
                consumer,
                session.clone(),
            ));
        }
        // No handler runs before every listener is subscribed, so a failed start runs none.
        let consumers = subscribed.into_iter().collect();
        self.subscribed.store(true, Ordering::SeqCst);
        Ok(Session {
            connection,
            _channels: channels,
            consumers,
            _alive: alive,
        })
    }

    fn handlers(&self) -> std::sync::MutexGuard<'_, JoinSet<()>> {
        self.handlers.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Keeps a session open until `stop`, then ends it.
async fn supervise(shared: Arc<Shared>, mut session: Option<Session>) {
    let mut delay = FIRST_DELAY;
    loop {
        if session.is_none() {
            let opened = tokio::select! {
                biased;
                () = shared.stopped() => break,
                opened = shared.open() => opened,
            };
            match opened {
                Ok(opened) => session = Some(opened),
                Err(error) => {
                    tracing::warn!(
                        target: TARGET,
                        error = %error,
                        "AMQP listeners are not subscribed; trying again"
                    );
                }
            }
        }
        if let Some(current) = &mut session {
            tracing::info!(target: TARGET, "AMQP listeners subscribed");
            let since = Instant::now();
            tokio::select! {
                biased;
                () = shared.stopped() => break,
                _ = current.consumers.join_next() => {}
            }
            shared.subscribed.store(false, Ordering::SeqCst);
            tracing::warn!(
                target: TARGET,
                "AMQP connection, channel or consumer lost; connecting again"
            );
            // A session that is lost at once again and again must not reset the pause.
            if since.elapsed() >= MAX_DELAY {
                delay = FIRST_DELAY;
            }
            // Awaited, so that no old consumer starts a handler from here on, also not after
            // the shutdown below has taken the handlers.
            current.consumers.shutdown().await;
            // Dropping it closes what is still open, and ends the retries it holds.
            session = None;
        }
        tokio::select! {
            biased;
            () = shared.stopped() => break,
            () = tokio::time::sleep(delay) => {}
        }
        delay = (delay * 2).min(MAX_DELAY);
    }
    shared.subscribed.store(false, Ordering::SeqCst);
    let deadline = shared.stopping.borrow().unwrap_or_else(Instant::now);
    if let Some(session) = &mut session {
        // Dropping a consumer cancels it. After this no handler starts; the messages that wait
        // for one stay unacknowledged.
        session.consumers.shutdown().await;
    }
    let mut handlers = std::mem::take(&mut *shared.handlers());
    while let Ok(Some(_)) = tokio::time::timeout_at(deadline, handlers.join_next()).await {}
    if !handlers.is_empty() {
        tracing::warn!(
            target: TARGET,
            handlers = handlers.len(),
            "AMQP handlers abandoned at shutdown; their messages are delivered again"
        );
    }
    // Aborts them without waiting: a handler that blocks its thread cannot be stopped.
    drop(handlers);
    if let Some(session) = session {
        // Past the deadline the close is still sent, and not waited for.
        let close = session.connection.close(200, "OK".into());
        let _ = tokio::time::timeout_at(deadline, close).await;
    }
    let _ = tokio::time::timeout_at(deadline, shared.retries.close()).await;
    tracing::info!(target: TARGET, "AMQP listeners stopped");
}

/// Starts a handler for each message of `consumer`, in order, as permits allow. It returns when
/// the consumer ends, which it also notices while every handler is busy. The messages that
/// still wait then come again.
async fn consume(
    shared: Arc<Shared>,
    subscription: Arc<Subscription>,
    mut consumer: Consumer,
    session: watch::Receiver<()>,
) {
    // The prefetch limits its length.
    let mut waiting = VecDeque::new();
    loop {
        tokio::select! {
            biased;
            next = next(&mut consumer) => {
                match next {
                    Some(Ok(delivery)) => waiting.push_back(delivery),
                    Some(Err(_)) | None => return,
                }
            }
            permit = subscription.permits.clone().acquire_owned(), if !waiting.is_empty() => {
                // The semaphore is never closed.
                let (Ok(permit), Some(delivery)) = (permit, waiting.pop_front()) else {
                    return;
                };
                let limit = shared.settings.connect_timeout;
                let signals = Signals {
                    stopping: shared.stopping.subscribe(),
                    session: session.clone(),
                };
                let mut handlers = shared.handlers();
                // Forget the finished ones.
                while handlers.try_join_next().is_some() {}
                let meters = shared.meters();
                handlers.spawn(handle(
                    subscription.clone(),
                    delivery,
                    permit,
                    limit,
                    signals,
                    meters,
                ));
            }
        }
    }
}

async fn next(consumer: &mut Consumer) -> Option<lapin::Result<lapin::message::Delivery>> {
    std::future::poll_fn(|cx| Pin::new(&mut *consumer).poll_next(cx)).await
}

/// Runs the handler for one message and settles the message.
async fn handle(
    subscription: Arc<Subscription>,
    delivery: lapin::message::Delivery,
    _permit: OwnedSemaphorePermit,
    limit: Duration,
    signals: Signals,
    meters: Meters,
) {
    let acker = delivery.acker.clone();
    let message = Delivery::from_broker(delivery);
    let retry = subscription.retry.as_ref();
    // The retry sends the body again. Another listener's message is not kept.
    let mut job = retry.map(|retry| (retry, message.clone()));
    let handler = subscription.handler.clone();
    // The body is not a job, or not what another listener reads.
    let mut invalid = false;
    // Only jobs have meters.
    let queue = retry.map(|_| subscription.topology.queue.as_str());
    let settled = |outcome| {
        if let Some(queue) = queue {
            meters.settled(queue, outcome);
        }
    };
    let started = Instant::now();
    // A task of its own contains a panic. The set aborts it together with this one.
    let mut run = JoinSet::new();
    run.spawn(async move { handler(message).await });
    let listener = subscription.name.as_str();
    let result = run.join_next().await;
    // A body that is not a job runs nothing, and an abandoned run has not ended.
    let ran = match &result {
        Some(Ok(result)) => *result != Err(HandlerError::Decode),
        Some(Err(error)) => error.is_panic(),
        None => false,
    };
    if let Some(queue) = queue.filter(|_| ran) {
        meters.ran(queue, started.elapsed());
    }
    match result {
        Some(Ok(Ok(()))) => {
            settled(Outcome::Success);
            // It fails when the connection is lost. The message then comes again.
            let _ = tokio::time::timeout(limit, acker.ack(BasicAckOptions::default())).await;
            return;
        }
        Some(Ok(Err(error))) => {
            tracing::error!(target: TARGET, listener, error = %error, "AMQP listener failed");
            if error == HandlerError::Decode {
                // Another run would read the same body.
                job = None;
                invalid = true;
            }
        }
        // The panic message can quote the body, so it is not logged here.
        Some(Err(error)) if error.is_panic() => {
            tracing::error!(target: TARGET, listener, "AMQP listener panicked");
        }
        // Aborted: the message comes again.
        Some(Err(_)) | None => return,
    }
    if let Some((retry, message)) = job {
        let attempt = attempt_of(message.headers());
        if attempt < retry.attempts {
            // Boxed: the future contains a connection attempt, which every handler's task would
            // otherwise have room for.
            let published =
                Box::pin(retry.publish(&subscription, &message, attempt, &acker, signals)).await;
            // Only a job that the broker has on the wait queue may leave this one.
            if published {
                settled(Outcome::Retry);
                let _ = tokio::time::timeout(limit, acker.ack(BasicAckOptions::default())).await;
            }
            return;
        }
    }
    settled(if invalid {
        Outcome::Invalid
    } else {
        Outcome::Dead
    });
    let requeue = subscription.dead_letter_queue;
    if requeue {
        tokio::time::sleep(REQUEUE_DELAY).await;
    }
    let options = BasicNackOptions {
        requeue,
        ..BasicNackOptions::default()
    };
    let _ = tokio::time::timeout(limit, acker.nack(options)).await;
}

impl Retry {
    /// Puts the job of `message`, whose run `attempt` failed, on its wait queue. It repeats a
    /// failed publish until one succeeds, and gives up with `false` when the container stops or
    /// the broker takes the delivery back: the job then comes again, and a copy on the wait
    /// queue would double it.
    async fn publish(
        &self,
        subscription: &Subscription,
        message: &Delivery,
        attempt: u32,
        acker: &Acker,
        mut signals: Signals,
    ) -> bool {
        let delay = delay_for(&self.delays, attempt);
        let queue = wait_queue_name(subscription.topology.queue.as_str(), delay);
        let mut pause = FIRST_DELAY;
        loop {
            if acker.poisoned() {
                return false;
            }
            // Connecting has a limit of its own, `connect-timeout`: within `publish-timeout`
            // alone, a slow connect would fail every time. A stop does not cut this off: both
            // limits apply, and the deadline of the stop.
            let published = tokio::select! {
                biased;
                _ = signals.session.changed() => return false,
                published = async {
                    self.template.check().await?;
                    self.template.publish_retry(&queue, message.body(), attempt + 1).await
                } => published,
            };
            let Err(error) = published else {
                return true;
            };
            tracing::warn!(
                target: TARGET,
                listener = subscription.name.as_str(),
                queue = %queue,
                error = %error,
                "the retry of a job could not be published; the job is kept"
            );
            tokio::select! {
                biased;
                _ = signals.session.changed() => return false,
                // Also when the container is gone.
                _ = signals.stopping.wait_for(Option::is_some) => return false,
                () = tokio::time::sleep(pause) => {}
            }
            pause = (pause * 2).min(MAX_DELAY);
        }
    }
}
