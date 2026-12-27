//! [`Member`], one consumer of the group: a thread that polls, runs the handlers one after
//! another and stores the offsets of the records that are done.
//!
//! Only this thread touches the consumer. The rebalance callback runs inside its polls, and it
//! may wait for a handler, which is why no Tokio thread polls. `librdkafka` commits the stored
//! offsets every second, before a revoked partition is given up and when the consumer closes.
//!
//! A record that fails holds its partition ([`Held`]) until a later run succeeds or its copy is
//! in the dead-letter topic. The copy is published by a task, so that the handlers of the other
//! partitions go on meanwhile.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::CStr;
use std::mem;
use std::ops::Bound;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rdkafka::ClientConfig;
use rdkafka::TopicPartitionList;
use rdkafka::bindings::{self, rd_kafka_resp_err_t};
use rdkafka::client::ClientContext;
use rdkafka::config::RDKafkaLogLevel;
use rdkafka::consumer::{BaseConsumer, CommitMode, Consumer, ConsumerContext, Rebalance};
use rdkafka::error::{KafkaError as ClientError, KafkaResult, RDKafkaErrorCode};
use rdkafka::message::{BorrowedMessage, Header, Message, OwnedHeaders};
use tokio::runtime::Handle;
use tokio::task::{AbortHandle, JoinSet};

use super::client::{LogContext, client_config};
use super::container::{FAR_FUTURE, FIRST_DELAY, MAX_DELAY, Shared, Subscription, TARGET};
use super::{HandlerError, KafkaError, Record};

/// How long the thread waits for a record or a handler before it looks at everything else: a
/// stop, a rebalance, the poll interval.
const TICK: Duration = Duration::from_millis(100);

/// How long the thread waits for a dead-letter copy before it looks for new records, when no
/// handler runs.
const COPY_TICK: Duration = Duration::from_millis(10);

/// How many events are served in a tick while a handler runs. A poll serves one event.
const EVENTS_PER_TICK: usize = 20;

/// How long a consumer that had a fatal error is polled so that it leaves the group, normally
/// and while the container stops. A cluster that answers needs some milliseconds.
const LEAVE_TIME: Duration = Duration::from_secs(2);
const LEAVE_TIME_AT_STOP: Duration = Duration::from_millis(300);

/// A partition whose queue has reached one of these is paused at the next tick, and flows again
/// when half of it is left. A pause makes `librdkafka` drop what it has fetched ahead, and after
/// one it can take a second until it fetches again, so a pause for every handler would hold up
/// each record that follows.
const MAX_QUEUED: usize = 500;
const MAX_QUEUED_BYTES: usize = 1024 * 1024;

/// What a dead-letter copy has in addition to the headers of its record.
const ORIGINAL_TOPIC: &str = "x-oxbloom-original-topic";
const ORIGINAL_PARTITION: &str = "x-oxbloom-original-partition";
const ORIGINAL_OFFSET: &str = "x-oxbloom-original-offset";

/// `librdkafka`'s defaults.
const SESSION_TIMEOUT: Duration = Duration::from_secs(45);
const POLL_INTERVAL: Duration = Duration::from_secs(300);

/// The longest `max.poll.interval.ms` that `librdkafka` takes.
const MAX_POLL_INTERVAL: Duration = Duration::from_secs(86400);

type GroupConsumer = BaseConsumer<Member>;

/// One consumer of a listener. It is also the context of its `librdkafka` client; a clone
/// shares the state.
#[derive(Clone)]
pub(super) struct Member {
    shared: Arc<Shared>,
    subscription: Arc<Subscription>,
    /// Whether the consumer is in the group.
    joined: Arc<AtomicBool>,
    runtime: Handle,
    log: Arc<LogContext>,
    /// Locked only by the thread of this consumer, so never while it polls: the rebalance
    /// callback locks it too.
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    /// The assigned partitions.
    partitions: BTreeMap<i32, Partition>,
    /// The partition whose record ran last.
    last: Option<i32>,
    /// The one handler that runs.
    running: Option<Running>,
}

#[derive(Default)]
struct Partition {
    /// The records that are fetched and wait, each with its size.
    queue: VecDeque<(Record, usize)>,
    /// The size of the queue.
    bytes: usize,
    /// The record that failed. Nothing after it may run, and the partition is paused.
    held: Option<Held>,
    /// Whether `librdkafka` was told to fetch no more of it.
    paused: bool,
}

/// A record that failed and is not done.
struct Held {
    record: Record,
    /// How often its handler failed.
    failures: u32,
    /// The next pause of those that grow.
    pause: Duration,
    step: Step,
}

/// What a held record waits for.
enum Step {
    /// To run again at this time.
    Run(Instant),
    /// The end of its handler.
    Runs,
    /// To be published to the dead-letter topic at this time.
    Publish(Instant),
    /// The confirmation of its copy. Closed without one when the runtime is gone.
    Publishes(mpsc::Receiver<Result<(), KafkaError>>),
}

struct Running {
    record: Record,
    /// Closed without an outcome when the task was aborted or its runtime is gone.
    outcome: mpsc::Receiver<Outcome>,
    task: AbortHandle,
    /// The partition was given up. The result counts for nothing.
    abandoned: bool,
}

enum Outcome {
    Returned(Result<(), HandlerError>),
    Panicked,
}

impl State {
    /// Takes the next record to run, a new one or one whose pause is over. The partitions take
    /// turns.
    fn next(&mut self) -> Option<Record> {
        let now = Instant::now();
        let after = self.last.map_or(Bound::Unbounded, Bound::Excluded);
        let until = self.last.map_or(Bound::Unbounded, Bound::Included);
        let turns = self
            .partitions
            .range((after, Bound::Unbounded))
            .chain(self.partitions.range((Bound::Unbounded, until)));
        let (&number, _) = turns
            .into_iter()
            .find(|(_, partition)| partition.is_ready(now))?;
        self.last = Some(number);
        let partition = self.partitions.get_mut(&number)?;
        if let Some(held) = &mut partition.held {
            held.step = Step::Runs;
            return Some(held.record.clone());
        }
        let (record, size) = partition.queue.pop_front()?;
        partition.bytes -= size;
        Some(record)
    }

    fn push(&mut self, record: Record, size: usize) {
        // A record of a partition that is no longer assigned belongs to another consumer.
        if let Some(partition) = self.partitions.get_mut(&record.partition()) {
            partition.bytes += size;
            partition.queue.push_back((record, size));
        }
    }

    /// How long nothing has to be done for the held records, at most a tick.
    fn idle(&self) -> Duration {
        let now = Instant::now();
        let held = self.partitions.values().filter_map(|p| p.held.as_ref());
        let times = held.filter_map(|held| match held.step {
            Step::Run(at) | Step::Publish(at) => Some(at.saturating_duration_since(now)),
            Step::Runs | Step::Publishes(_) => None,
        });
        times.fold(TICK, Duration::min)
    }

    /// Whether something of the partitions `numbers` is under way: the handler or a copy.
    fn is_busy(&self, numbers: &[i32]) -> bool {
        self.runs(numbers)
            || numbers.iter().any(|number| {
                let held = self.partitions.get(number).and_then(|p| p.held.as_ref());
                held.is_some_and(|held| matches!(held.step, Step::Publishes(_)))
            })
    }

    /// Whether the running handler, unless abandoned, is of one of the partitions `numbers`.
    fn runs(&self, numbers: &[i32]) -> bool {
        let running = self.running.as_ref();
        running.is_some_and(|r| !r.abandoned && numbers.contains(&r.record.partition()))
    }
}

impl Partition {
    /// Whether it has a record to run now.
    fn is_ready(&self, now: Instant) -> bool {
        match &self.held {
            None => !self.queue.is_empty(),
            Some(held) => matches!(held.step, Step::Run(at) if at <= now),
        }
    }

    /// Whether it should be paused now.
    fn pauses(&self) -> bool {
        // Paused, it stays so until half of the queue is left.
        let part = if self.paused { 2 } else { 1 };
        self.held.is_some()
            || self.queue.len() >= MAX_QUEUED / part
            || self.bytes >= MAX_QUEUED_BYTES / part
    }
}

impl Held {
    /// Takes the next of the pauses that grow, up to [`MAX_DELAY`].
    fn grow(&mut self) -> Duration {
        let pause = self.pause;
        // A configured pause can be zero, or longer than the limit.
        let most = MAX_DELAY.max(pause);
        self.pause = pause.saturating_mul(2).clamp(FIRST_DELAY, most);
        pause
    }
}

/// The time after `pause`, which the settings do not limit.
fn after(pause: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(pause).unwrap_or_else(|| now + FAR_FUTURE)
}

/// The headers of the dead-letter copy of `record`: its own ones, copied by `librdkafka` and so
/// byte for byte, and where it comes from.
fn copied_headers(record: &Record) -> OwnedHeaders {
    let added = [
        (ORIGINAL_TOPIC, record.topic().to_owned()),
        (ORIGINAL_PARTITION, record.partition().to_string()),
        (ORIGINAL_OFFSET, record.offset().to_string()),
    ];
    let own = record.message().headers().cloned().unwrap_or_default();
    added.iter().fold(own, |headers, (key, value)| {
        headers.insert(Header {
            key,
            value: Some(value),
        })
    })
}

/// The size of the body, the key and the headers.
fn size(message: &BorrowedMessage<'_>) -> usize {
    message.payload_len() + message.key_len() + headers_size(message)
}

/// The size of the header names and values.
///
/// It asks `librdkafka`, because `rdkafka` gives no header without its name and panics on a name
/// that is not UTF-8, which any producer can send.
fn headers_size(message: &BorrowedMessage<'_>) -> usize {
    let mut headers = ptr::null_mut();
    // SAFETY: the pointer is to the message that `message` keeps alive. The headers that are
    // written to `headers` belong to it.
    let error = unsafe { bindings::rd_kafka_message_headers(message.ptr(), &mut headers) };
    if error != rd_kafka_resp_err_t::RD_KAFKA_RESP_ERR_NO_ERROR {
        return 0;
    }
    let mut size = 0;
    for index in 0.. {
        let (mut name, mut value, mut length) = (ptr::null(), ptr::null(), 0);
        // SAFETY: `headers` is valid as long as `message`, see above, and an index past the end
        // is answered with an error.
        let error = unsafe {
            bindings::rd_kafka_header_get_all(headers, index, &mut name, &mut value, &mut length)
        };
        if error != rd_kafka_resp_err_t::RD_KAFKA_RESP_ERR_NO_ERROR {
            break;
        }
        // SAFETY: without an error `name` is a C string that belongs to `headers`.
        size += unsafe { CStr::from_ptr(name) }.count_bytes() + length;
    }
    size
}

impl Member {
    pub(super) fn new(
        shared: Arc<Shared>,
        subscription: Arc<Subscription>,
        joined: Arc<AtomicBool>,
        runtime: Handle,
    ) -> Self {
        Self {
            log: Arc::new(LogContext::new(&shared.settings)),
            shared,
            subscription,
            joined,
            runtime,
            state: Arc::default(),
        }
    }

    /// Consumes until the container stops. A consumer that fails is built again.
    pub(super) fn run(self) {
        let listener = self.subscription.name.as_str();
        let mut delay = FIRST_DELAY;
        while !self.shared.stops() {
            let since = Instant::now();
            let failure = match self.connect() {
                Ok(consumer) => {
                    let failure = self.consume(&consumer).err();
                    if failure.is_none() {
                        self.drain(Some(&consumer));
                    }
                    // It can also fail while it drains.
                    if failure.is_some() || consumer.client().fatal_error().is_some() {
                        self.discard(consumer);
                    } else {
                        // Commits what is stored and leaves the group.
                        drop(consumer);
                    }
                    self.reset();
                    failure
                }
                Err(error) => Some(error),
            };
            let Some(error) = failure else { return };
            tracing::error!(
                target: TARGET,
                listener,
                code = ?error.rdkafka_error_code(),
                "the Kafka consumer failed and is built again"
            );
            // A consumer that fails at once again and again must not reset the pause.
            if since.elapsed() >= MAX_DELAY {
                delay = FIRST_DELAY;
            }
            let until = Instant::now() + delay;
            while !self.shared.stops() && Instant::now() < until {
                std::thread::sleep(TICK);
            }
            delay = (delay * 2).min(MAX_DELAY);
        }
        // Stopped between two consumers: a handler of the last one can still run.
        self.drain(None);
    }

    /// Leaves the group with a consumer that had a fatal error, and leaks its client.
    ///
    /// `librdkafka` 2.16 never finishes closing such a client, and spins on a core while it
    /// tries. Left alone, the client is idle, but it goes on with its heartbeats and so keeps
    /// its partitions until `max.poll.interval.ms` has passed. That is why it leaves first.
    fn discard(&self, consumer: GroupConsumer) {
        // Nothing can be committed, so the handler is abandoned and the partitions are
        // forgotten at once: the revoke then waits neither for it nor for a copy.
        self.reset();
        consumer.unsubscribe();
        // The polls serve the revoke, and the client then leaves by itself.
        let since = Instant::now();
        let limit = || match self.shared.stops() {
            true => LEAVE_TIME_AT_STOP,
            false => LEAVE_TIME,
        };
        while since.elapsed() < limit() && !self.left(TICK).is_zero() {
            let _ = consumer.poll(self.left(TICK));
        }
        // Without a poll it calls nothing of this consumer any more.
        std::mem::forget(consumer);
    }

    fn connect(&self) -> KafkaResult<GroupConsumer> {
        let consumer: GroupConsumer = self.config().create_with_context(self.clone())?;
        consumer.subscribe(&[&self.subscription.topic])?;
        Ok(consumer)
    }

    /// The properties of the consumer. As with [`client_config`], never log or print them.
    fn config(&self) -> ClientConfig {
        let settings = &self.shared.settings;
        // A rebalance may wait for a handler, and nothing is polled meanwhile.
        let waiting = settings.shutdown_timeout.saturating_add(POLL_INTERVAL);
        let interval = self.shared.max_poll_interval.get().copied();
        let interval = interval.unwrap_or(waiting).min(MAX_POLL_INTERVAL);
        let mut config = client_config(settings, &self.shared.tls);
        config
            // The default will change to `consumer`, which refuses some of the properties below.
            .set("group.protocol", "classic")
            .set("group.id", settings.group_id.as_deref().unwrap_or_default())
            .set("allow.auto.create.topics", "false")
            .set("auto.offset.reset", "earliest")
            // Commits only what `store_offset` has stored.
            .set("enable.auto.commit", "true")
            .set("enable.auto.offset.store", "false")
            .set("auto.commit.interval.ms", "1000")
            // A rebalance takes from a consumer only the partitions that move, so only their
            // handlers are waited for.
            .set("partition.assignment.strategy", "cooperative-sticky")
            .set("max.poll.interval.ms", interval.as_millis().to_string())
            .set(
                "session.timeout.ms",
                interval.min(SESSION_TIMEOUT).as_millis().to_string(),
            )
            // Bounds how long a topic or partition that appears stays unnoticed. The default
            // is five minutes.
            .set("topic.metadata.refresh.interval.ms", "30000");
        config
    }

    /// The loop. It returns `Ok` when the container stops, and the error that ended the
    /// consumer otherwise.
    fn consume(&self, consumer: &GroupConsumer) -> KafkaResult<()> {
        let mut served = Instant::now();
        while !self.shared.stops() {
            self.run_next();
            self.publish_copies();
            let handles = self.wait(Some(consumer), TICK);
            let limit = if handles { Duration::ZERO } else { COPY_TICK };
            let copies = self.wait_for_copies(consumer, limit);
            if handles {
                // The queue can keep handlers running without an end; polling goes on.
                if served.elapsed() >= TICK {
                    self.serve(consumer)?;
                    served = Instant::now();
                }
            } else {
                let idle = if copies {
                    Duration::ZERO
                } else {
                    self.state().idle()
                };
                self.fetch(consumer, idle)?;
                served = Instant::now();
            }
        }
        Ok(())
    }

    /// Starts the handler of the next record that waits, unless one runs. An abandoned one
    /// counts: the concurrency limits all of them.
    fn run_next(&self) {
        let mut state = self.state();
        if state.running.is_some() {
            return;
        }
        let Some(record) = state.next() else { return };
        let (sender, outcome) = mpsc::channel();
        let handler = self.subscription.handler.clone();
        let argument = record.clone();
        let task = self.runtime.spawn(async move {
            // A task of its own contains a panic. The set aborts it together with this one.
            let mut run = JoinSet::new();
            run.spawn(async move { handler(argument).await });
            let outcome = match run.join_next().await {
                Some(Ok(result)) => Outcome::Returned(result),
                Some(Err(error)) if error.is_panic() => Outcome::Panicked,
                Some(Err(_)) | None => return,
            };
            let _ = sender.send(outcome);
        });
        state.running = Some(Running {
            record,
            outcome,
            task: task.abort_handle(),
            abandoned: false,
        });
    }

    /// Waits for the running handler, up to `timeout`, and settles its record. False when none
    /// runs.
    fn wait(&self, consumer: Option<&GroupConsumer>, timeout: Duration) -> bool {
        let mut state = self.state();
        let Some(running) = state.running.take() else {
            return false;
        };
        let outcome = match running.outcome.recv_timeout(timeout) {
            Ok(outcome) => Some(outcome),
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => {
                state.running = Some(running);
                return true;
            }
        };
        self.settle(consumer, &mut state, &running, outcome);
        true
    }

    /// Settles the record of a handler that has ended. A record that is done has its offset
    /// stored; another one holds its partition until its next step.
    fn settle(
        &self,
        consumer: Option<&GroupConsumer>,
        state: &mut State,
        running: &Running,
        outcome: Option<Outcome>,
    ) {
        let listener = self.subscription.name.as_str();
        let record = &running.record;
        let (topic, partition, offset) = (record.topic(), record.partition(), record.offset());
        let dead_letters = self.subscription.dead_letters.is_some();
        let undecodable = matches!(outcome, Some(Outcome::Returned(Err(HandlerError::Decode))));
        let done = match &outcome {
            Some(Outcome::Returned(Ok(()))) => true,
            Some(Outcome::Returned(Err(_)))
                if undecodable && !dead_letters && !running.abandoned =>
            {
                tracing::error!(
                    target: TARGET,
                    listener, topic, partition, offset,
                    "a record of a dead-letter topic could not be decoded and is skipped"
                );
                true
            }
            Some(Outcome::Returned(Err(error))) => {
                tracing::error!(
                    target: TARGET,
                    listener, topic, partition, offset,
                    error = %error,
                    "Kafka listener failed"
                );
                false
            }
            // The panic message can quote the body, so it is not logged here.
            Some(Outcome::Panicked) => {
                tracing::error!(
                    target: TARGET,
                    listener, topic, partition, offset,
                    "Kafka listener panicked"
                );
                false
            }
            None => {
                tracing::warn!(
                    target: TARGET,
                    listener, topic, partition, offset,
                    "a Kafka handler ended without a result"
                );
                false
            }
        };
        if running.abandoned {
            return;
        }
        let Some(partition) = state.partitions.get_mut(&partition) else {
            return;
        };
        let held = partition.held.take();
        if done {
            if let Some(consumer) = consumer {
                self.store(consumer, record);
            }
            return;
        }
        let settings = &self.shared.settings;
        let mut held = held.unwrap_or_else(|| Held {
            record: record.clone(),
            failures: 0,
            pause: settings.retry_delay,
            step: Step::Runs,
        });
        held.step = if outcome.is_none() {
            // It is no failure of the handler, and it lasts when the runtime is gone.
            Step::Run(after(held.grow()))
        } else {
            held.failures = held.failures.saturating_add(1);
            if !dead_letters {
                Step::Run(after(held.grow()))
            } else if undecodable || held.failures >= settings.retry_attempts {
                held.pause = settings.retry_delay;
                Step::Publish(Instant::now())
            } else {
                Step::Run(after(settings.retry_delay))
            }
        };
        partition.held = Some(held);
    }

    /// Stores the offset of a record that is done; `librdkafka` commits the one after it.
    fn store(&self, consumer: &GroupConsumer, record: &Record) {
        let (topic, partition, offset) = (record.topic(), record.partition(), record.offset());
        // It fails when the partition was lost, and the record then comes again.
        if consumer.store_offset(topic, partition, offset).is_err() {
            tracing::warn!(
                target: TARGET,
                listener = self.subscription.name.as_str(),
                topic, partition, offset,
                "the offset of a Kafka record could not be stored; it runs again"
            );
        }
    }

    /// Starts to publish the dead-letter copies that are due.
    fn publish_copies(&self) {
        let Some(topic) = &self.subscription.dead_letters else {
            return;
        };
        let now = Instant::now();
        for partition in self.state().partitions.values_mut() {
            let Some(held) = &mut partition.held else {
                continue;
            };
            if !matches!(held.step, Step::Publish(at) if at <= now) {
                continue;
            }
            let (sender, outcome) = mpsc::channel();
            let (shared, topic, record) = (self.shared.clone(), topic.clone(), held.record.clone());
            // It is limited by `publish-timeout`.
            self.runtime.spawn(async move {
                let (key, body) = (record.message().key(), record.message().payload());
                let headers = copied_headers(&record);
                let published = shared.dead_letters.publish_raw(&topic, key, body, headers);
                let _ = sender.send(published.await);
            });
            held.step = Step::Publishes(outcome);
        }
    }

    /// Waits for one of the copies on their way, up to `timeout`, and settles the records of
    /// those that have ended. False when there is none.
    fn wait_for_copies(&self, consumer: &GroupConsumer, mut timeout: Duration) -> bool {
        let mut found = false;
        for partition in self.state().partitions.values_mut() {
            let Some(held) = &mut partition.held else {
                continue;
            };
            let Step::Publishes(outcome) = &held.step else {
                continue;
            };
            found = true;
            let published = match outcome.recv_timeout(mem::take(&mut timeout)) {
                Ok(published) => published,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => Err(KafkaError::Publish),
            };
            let listener = self.subscription.name.as_str();
            let record = &held.record;
            let (topic, number, offset) = (record.topic(), record.partition(), record.offset());
            match published {
                Ok(()) => {
                    tracing::warn!(
                        target: TARGET,
                        listener, topic, partition = number, offset,
                        "the Kafka record is now in the dead-letter topic"
                    );
                    self.store(consumer, record);
                    partition.held = None;
                }
                Err(error) => {
                    tracing::error!(
                        target: TARGET,
                        listener, topic, partition = number, offset,
                        error = %error,
                        "a Kafka record could not be published to the dead-letter topic; its \
                         partition waits"
                    );
                    held.step = Step::Publish(after(held.grow()));
                }
            }
        }
        found
    }

    /// Pauses the partitions that have enough queued or are held, and resumes the others.
    /// It comes before every poll, which could otherwise queue records without a limit.
    fn regulate(&self, consumer: &GroupConsumer) {
        let mut state = self.state();
        for (number, partition) in &mut state.partitions {
            let pauses = partition.pauses();
            if pauses != partition.paused {
                let mut list = TopicPartitionList::new();
                list.add_partition(&self.subscription.topic, *number);
                let done = if pauses {
                    consumer.pause(&list)
                } else {
                    consumer.resume(&list)
                };
                // Tried again before the next poll otherwise.
                if done.is_ok() {
                    partition.paused = pauses;
                }
            }
        }
    }

    /// Waits up to `timeout` for a record and takes over what is fetched with it.
    fn fetch(&self, consumer: &GroupConsumer, timeout: Duration) -> KafkaResult<()> {
        self.regulate(consumer);
        let (mut records, mut bytes) = (0, 0);
        let mut polled = consumer.poll(timeout);
        while let Some(result) = polled {
            bytes += self.take(result)?;
            records += 1;
            if records >= MAX_QUEUED || bytes >= MAX_QUEUED_BYTES || self.shared.stops() {
                break;
            }
            polled = consumer.poll(Duration::ZERO);
        }
        Ok(())
    }

    /// Serves the events that wait and queues a few records, while a handler runs.
    fn serve(&self, consumer: &GroupConsumer) -> KafkaResult<()> {
        self.regulate(consumer);
        let mut bytes = 0;
        for _ in 0..EVENTS_PER_TICK {
            // `None` can be an event that was served, so it is no sign of the end.
            if let Some(result) = consumer.poll(Duration::ZERO) {
                bytes += self.take(result)?;
            }
            if bytes >= MAX_QUEUED_BYTES {
                break;
            }
        }
        Ok(())
    }

    /// Queues a polled record and returns its size. Only a fatal error is one here:
    /// `librdkafka` recovers from the others, and the context has logged them.
    fn take(&self, polled: KafkaResult<BorrowedMessage<'_>>) -> KafkaResult<usize> {
        match polled {
            Ok(message) => {
                let size = size(&message);
                let record = Record::from_message(message.detach());
                self.state().push(record, size);
                Ok(size)
            }
            Err(error @ ClientError::MessageConsumptionFatal(_)) => Err(error),
            Err(_) => Ok(0),
        }
    }

    /// Waits for the running handler and the copies on their way until the deadline of the stop,
    /// then aborts the handler. It starts nothing: a record that is held comes again.
    fn drain(&self, consumer: Option<&GroupConsumer>) {
        if let Some(consumer) = consumer {
            // Should the process end before the consumer is closed.
            let _ = consumer.commit_consumer_state(CommitMode::Async);
        }
        loop {
            let handles = self.wait(consumer, self.left(TICK));
            let limit = if handles {
                Duration::ZERO
            } else {
                self.left(TICK)
            };
            let copies = consumer.is_some_and(|c| self.wait_for_copies(c, limit));
            if !(handles || copies) || self.left(TICK).is_zero() {
                break;
            }
            if let Some(consumer) = consumer {
                let _ = self.serve(consumer);
            }
        }
        if let Some(running) = self.state().running.take() {
            running.task.abort();
            tracing::warn!(
                target: TARGET,
                listener = self.subscription.name.as_str(),
                topic = running.record.topic(),
                partition = running.record.partition(),
                offset = running.record.offset(),
                "Kafka handler aborted at shutdown; its record runs again"
            );
        }
    }

    /// What is left of `timeout` when the container stops.
    fn left(&self, timeout: Duration) -> Duration {
        match self.shared.stop_deadline() {
            Some(deadline) => timeout.min(deadline.saturating_duration_since(Instant::now())),
            None => timeout,
        }
    }

    /// Gives up the running handler: it finishes, and its result counts for nothing.
    fn abandon(&self) {
        if let Some(running) = &mut self.state().running {
            running.abandoned = true;
        }
    }

    /// Forgets the partitions of a consumer that is gone. A handler that still runs stays,
    /// abandoned: nothing of it can be committed.
    fn reset(&self) {
        self.joined.store(false, Ordering::SeqCst);
        self.abandon();
        self.state().partitions.clear();
    }

    fn assigned(&self, consumer: &GroupConsumer, list: &TopicPartitionList) {
        let mut state = self.state();
        for element in list.elements() {
            state
                .partitions
                .insert(element.partition(), Partition::default());
        }
        // `librdkafka` keeps the pause of a partition that was given up and comes back.
        let _ = consumer.resume(list);
        tracing::info!(
            target: TARGET,
            listener = self.subscription.name.as_str(),
            topic = self.subscription.topic.as_str(),
            partitions = state.partitions.len(),
            "Kafka listener joined the group"
        );
        self.joined.store(true, Ordering::SeqCst);
    }

    /// Settles the running handler and the copies of the partitions that `list` takes away, then
    /// forgets those partitions. `librdkafka` commits the stored offsets before it gives them up.
    fn revoked(&self, consumer: &GroupConsumer, list: &TopicPartitionList) {
        self.joined.store(false, Ordering::SeqCst);
        let numbers: Vec<_> = list.elements().iter().map(|e| e.partition()).collect();
        // Nothing of a lost partition can be committed, so nothing of it is waited for.
        if !consumer.assignment_lost() {
            let since = Instant::now();
            let limit = self.shared.settings.shutdown_timeout;
            while self.state().is_busy(&numbers) {
                let left = self.left(limit.saturating_sub(since.elapsed()));
                let handles = self.wait(Some(consumer), left.min(TICK));
                let limit = if handles {
                    Duration::ZERO
                } else {
                    left.min(TICK)
                };
                self.wait_for_copies(consumer, limit);
                if left.is_zero() {
                    break;
                }
            }
        }
        if self.state().is_busy(&numbers) {
            // The handler can be of a partition that stays.
            if self.state().runs(&numbers) {
                self.abandon();
            }
            tracing::warn!(
                target: TARGET,
                listener = self.subscription.name.as_str(),
                topic = self.subscription.topic.as_str(),
                "a Kafka partition moves before its record is done; the record runs again elsewhere"
            );
        }
        let mut state = self.state();
        for number in &numbers {
            state.partitions.remove(number);
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ClientContext for Member {
    fn log(&self, level: RDKafkaLogLevel, facility: &str, message: &str) {
        self.log.log(level, facility, message);
    }

    fn error(&self, error: ClientError, reason: &str) {
        self.log.error(error, reason);
    }
}

impl ConsumerContext for Member {
    fn pre_rebalance(&self, consumer: &GroupConsumer, rebalance: &Rebalance<'_>) {
        if let Rebalance::Revoke(list) = rebalance {
            self.revoked(consumer, list);
        }
    }

    fn post_rebalance(&self, consumer: &GroupConsumer, rebalance: &Rebalance<'_>) {
        if let Rebalance::Assign(list) = rebalance {
            self.assigned(consumer, list);
        }
    }

    fn commit_callback(&self, result: KafkaResult<()>, _: &TopicPartitionList) {
        let Err(error) = result else { return };
        let code = error.rdkafka_error_code();
        if code != Some(RDKafkaErrorCode::NoOffset) {
            tracing::warn!(
                target: TARGET,
                listener = self.subscription.name.as_str(),
                topic = self.subscription.topic.as_str(),
                ?code,
                "Kafka offsets could not be committed; their records can run again"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use oxbloom_config::Config;
    use rdkafka::Timestamp;
    use rdkafka::message::{Header, OwnedHeaders, OwnedMessage};
    use rdkafka::mocking::MockCluster;
    use rdkafka::producer::{FutureProducer, FutureRecord};
    use rdkafka::types::RDKafkaApiKey;

    use super::*;
    use crate::kafka::{KafkaSettings, TlsMaterial};

    fn record(partition: i32, offset: i64) -> Record {
        let (time, topic) = (Timestamp::NotAvailable, "orders".to_owned());
        let body = Some(vec![0; 10]);
        Record::from_message(OwnedMessage::new(
            body, None, topic, time, partition, offset, None,
        ))
    }

    /// The record 0 of `partition`, held.
    fn held(partition: i32, step: Step) -> Held {
        Held {
            record: record(partition, 0),
            failures: 1,
            pause: Duration::ZERO,
            step,
        }
    }

    fn state(partitions: &[i32]) -> State {
        let partitions = partitions.iter().map(|p| (*p, Partition::default()));
        State {
            partitions: partitions.collect(),
            ..State::default()
        }
    }

    fn order(state: &mut State) -> Vec<(i32, i64)> {
        std::iter::from_fn(|| state.next())
            .map(|record| (record.partition(), record.offset()))
            .collect()
    }

    #[test]
    fn partitions_take_turns_and_a_held_one_waits_alone() {
        let mut state = state(&[0, 1, 2]);
        for partition in 0..3 {
            for offset in 0..2 {
                state.push(record(partition, offset), 10);
            }
        }
        // Not assigned, so it is another consumer's.
        state.push(record(3, 0), 10);
        state.partitions.get_mut(&1).unwrap().held = Some(held(1, Step::Run(after(TICK * 100))));
        assert_eq!(order(&mut state), [(0, 0), (2, 0), (0, 1), (2, 1)]);
        state.partitions.get_mut(&1).unwrap().held = None;
        assert_eq!(order(&mut state), [(1, 0), (1, 1)]);
        assert!(state.partitions.values().all(|p| p.bytes == 0));
    }

    #[test]
    fn a_partition_pauses_when_full_and_until_it_is_half_empty() {
        let mut state = state(&[0]);
        for offset in 0..MAX_QUEUED as i64 {
            assert!(!state.partitions[&0].pauses());
            state.push(record(0, offset), 10);
        }
        assert!(state.partitions[&0].pauses());
        state.partitions.get_mut(&0).unwrap().paused = true;
        while state.partitions[&0].pauses() {
            state.next().unwrap();
        }
        assert_eq!(state.partitions[&0].queue.len(), MAX_QUEUED / 2 - 1);
        state.partitions.get_mut(&0).unwrap().held = Some(held(0, Step::Runs));
        assert!(state.partitions[&0].pauses());
    }

    #[test]
    fn a_held_record_runs_again_when_its_pause_is_over_and_only_once() {
        let mut state = state(&[0]);
        state.push(record(0, 1), 10);
        let soon = Instant::now() + Duration::from_millis(30);
        state.partitions.get_mut(&0).unwrap().held = Some(held(0, Step::Run(soon)));
        assert!(state.next().is_none());
        let idle = state.idle();
        assert!(idle <= Duration::from_millis(30), "{idle:?}");
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(state.idle(), Duration::ZERO);
        assert_eq!(state.next().unwrap().offset(), 0);
        // It runs now, and the record after it waits.
        assert!(state.next().is_none());
        assert_eq!(state.idle(), TICK);
    }

    #[test]
    fn growing_pauses_start_as_configured_and_end_at_the_limit() {
        let pauses = |first: Duration| {
            let mut held = held(0, Step::Runs);
            held.pause = first;
            [(); 8].map(|()| held.grow().as_millis())
        };
        let second = Duration::from_secs(1);
        let expected = [1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000];
        assert_eq!(pauses(second), expected);
        assert_eq!(pauses(Duration::ZERO)[..4], [0, 200, 400, 800]);
        assert_eq!(pauses(second * 60), [60000; 8]);
        // No overflow, in `after` neither.
        assert_eq!(pauses(Duration::MAX)[7], Duration::MAX.as_millis());
        assert!(after(Duration::MAX) > Instant::now() + MAX_DELAY);
    }

    /// A member of a cluster that is not there, with `orders` partitions 0 and 1 and a handler
    /// that runs for `run`.
    fn member(run: Duration) -> (Member, GroupConsumer) {
        let (member, consumer) = member_on("127.0.0.1:1", run);
        *member.state() = state(&[0, 1]);
        member.state().push(record(0, 5), 10);
        member.run_next();
        (member, consumer)
    }

    fn member_on(servers: &str, run: Duration) -> (Member, GroupConsumer) {
        let toml = format!(
            "[kafka]\nbootstrap-servers = \"{servers}\"\ngroup-id = \"g\"\n\
             shutdown-timeout = \"300ms\""
        );
        let settings = KafkaSettings::from_config(&Config::from_str(&toml).unwrap()).unwrap();
        let subscription = Subscription {
            name: "Test::on_record".to_owned(),
            topic: "orders".to_owned(),
            dead_letters: Some("orders.dlq".to_owned()),
            handler: Arc::new(move |_| {
                Box::pin(async move {
                    tokio::time::sleep(run).await;
                    Err(HandlerError::Decode)
                })
            }),
        };
        let shared = Arc::new(Shared::new(settings, TlsMaterial::default(), Vec::new()));
        let runtime = Handle::current();
        let member = Member::new(shared, Arc::new(subscription), Arc::default(), runtime);
        let consumer = member.connect().unwrap();
        (member, consumer)
    }

    fn list(partition: i32) -> TopicPartitionList {
        let mut list = TopicPartitionList::new();
        list.add_partition("orders", partition);
        list
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_revoke_waits_for_the_handler_of_its_partition_up_to_the_limit() {
        let (member, consumer) = member(Duration::from_secs(1));
        tokio::task::spawn_blocking(move || {
            // The handler is of another partition.
            let started = Instant::now();
            member.revoked(&consumer, &list(1));
            assert!(started.elapsed() < Duration::from_millis(100));
            assert!(!member.state().running.as_ref().unwrap().abandoned);

            let started = Instant::now();
            member.revoked(&consumer, &list(0));
            let took = started.elapsed();
            assert!(took >= Duration::from_millis(300), "{took:?}");
            assert!(took < Duration::from_millis(900), "{took:?}");
            assert!(member.state().running.as_ref().unwrap().abandoned);
            assert!(member.state().partitions.is_empty());

            // The partition comes back while the abandoned handler runs: its record does not
            // run at the same time, and the late failure does not hold it.
            member.state().partitions = state(&[0]).partitions;
            member.state().push(record(0, 5), 10);
            member.run_next();
            assert_eq!(member.state().partitions[&0].queue.len(), 1);
            while member.wait(Some(&consumer), TICK) {}
            assert!(member.state().partitions[&0].held.is_none());
            member.run_next();
            assert!(member.state().running.is_some());
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_revoke_takes_the_result_of_a_handler_that_ends_in_time() {
        let (member, consumer) = member(Duration::from_millis(100));
        tokio::task::spawn_blocking(move || {
            let started = Instant::now();
            member.revoked(&consumer, &list(0));
            assert!(started.elapsed() < Duration::from_millis(290));
            assert!(member.state().running.is_none());
        })
        .await
        .unwrap();
    }

    /// A member whose partition 0 has a copy on its way, and the sender of its confirmation.
    fn copying() -> (Member, GroupConsumer, mpsc::Sender<Result<(), KafkaError>>) {
        let (member, consumer) = member_on("127.0.0.1:1", Duration::ZERO);
        *member.state() = state(&[0, 1]);
        let (sender, outcome) = mpsc::channel();
        let step = Step::Publishes(outcome);
        member.state().partitions.get_mut(&0).unwrap().held = Some(held(0, step));
        (member, consumer, sender)
    }

    #[tokio::test]
    async fn a_revoke_waits_for_a_copy_of_its_partition_up_to_the_limit() {
        let (member, consumer, sender) = copying();
        let started = Instant::now();
        member.revoked(&consumer, &list(1));
        assert!(started.elapsed() < Duration::from_millis(100));

        let sending = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            sender.send(Ok(())).unwrap();
        });
        let started = Instant::now();
        member.revoked(&consumer, &list(0));
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(90), "{took:?}");
        assert!(took < Duration::from_millis(290), "{took:?}");
        assert!(member.state().partitions.is_empty());
        sending.join().unwrap();

        let (member, consumer, _sender) = copying();
        let started = Instant::now();
        member.revoked(&consumer, &list(0));
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(300), "{took:?}");
        assert!(took < Duration::from_millis(900), "{took:?}");
        assert!(!member.state().partitions.contains_key(&0));
    }

    #[tokio::test]
    async fn a_stop_waits_for_a_copy_on_its_way() {
        let (member, consumer, sender) = copying();
        let sending = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            sender.send(Ok(())).unwrap();
        });
        member.drain(Some(&consumer));
        assert!(member.state().partitions[&0].held.is_none());
        sending.join().unwrap();
    }

    #[tokio::test]
    async fn a_copy_that_was_not_confirmed_is_published_again() {
        let (member, consumer, sender) = copying();
        // Without an answer, as when its task is gone.
        drop(sender);
        assert!(member.wait_for_copies(&consumer, TICK));
        assert!(!member.wait_for_copies(&consumer, TICK));
        let state = member.state();
        let held = state.partitions[&0].held.as_ref().unwrap();
        assert!(matches!(held.step, Step::Publish(_)));
        assert_eq!(held.failures, 1);
    }

    #[tokio::test]
    async fn a_tick_queues_no_more_than_the_byte_limit_and_counts_headers() {
        // Per record: 10 bytes of body, 3 of key, 4 + 6 of names and 100,000 of values.
        const SIZE: usize = 100_023;
        let cluster = MockCluster::new(1).unwrap();
        cluster.create_topic("orders", 1, 1).unwrap();
        let servers = cluster.bootstrap_servers();
        let mut config = ClientConfig::new();
        let producer: FutureProducer = config.set("bootstrap.servers", &servers).create().unwrap();
        let value = vec![0; 100_000];
        for _ in 0..EVENTS_PER_TICK {
            let headers = OwnedHeaders::new()
                .insert(Header {
                    key: "name",
                    value: Some(&value),
                })
                .insert(Header {
                    key: "absent",
                    value: None::<&[u8]>,
                });
            let record = FutureRecord::to("orders").key("key").payload("0123456789");
            producer
                .send(record.headers(headers), MAX_DELAY)
                .await
                .unwrap();
        }
        let (member, consumer) = member_on(&servers, Duration::ZERO);
        tokio::task::spawn_blocking(move || {
            let started = Instant::now();
            while member.state().partitions.is_empty() {
                assert!(started.elapsed() < MAX_DELAY);
                member.serve(&consumer).unwrap();
            }
            // Time to fetch them all ahead.
            std::thread::sleep(Duration::from_secs(2));
            let bytes = || member.state().partitions[&0].bytes;
            let before = bytes();
            member.serve(&consumer).unwrap();
            assert_eq!(bytes() % SIZE, 0);
            assert!((MAX_QUEUED_BYTES..MAX_QUEUED_BYTES + SIZE).contains(&(bytes() - before)));
        })
        .await
        .unwrap();
    }

    /// The mock cluster answers one heartbeat with each error it is given, so an error that is
    /// left tells that nobody sent a heartbeat.
    #[tokio::test]
    async fn a_consumer_with_a_fatal_error_leaves_the_group() {
        let cluster = MockCluster::new(1).unwrap();
        cluster.create_topic("orders", 1, 1).unwrap();
        let fence = [rd_kafka_resp_err_t::RD_KAFKA_RESP_ERR_FENCED_INSTANCE_ID];
        let servers = cluster.bootstrap_servers();
        let (member, consumer) = member_on(&servers, Duration::ZERO);
        let failed = |consumer: &GroupConsumer| {
            let started = Instant::now();
            while consumer.client().fatal_error().is_none() {
                assert!(started.elapsed() < MAX_DELAY, "no heartbeat was refused");
                let _ = consumer.poll(TICK);
            }
        };
        while member.state().partitions.is_empty() {
            member.serve(&consumer).unwrap();
        }
        cluster.request_errors(RDKafkaApiKey::Heartbeat, &fence);
        failed(&consumer);
        member.discard(consumer);
        assert!(member.state().partitions.is_empty());

        cluster.request_errors(RDKafkaApiKey::Heartbeat, &fence);
        // A heartbeat is due every 3 seconds.
        std::thread::sleep(Duration::from_secs(5));
        // Another group, as the mock cluster holds up a join that follows a leave.
        let mut config = member.config();
        config.set("group.id", "other");
        let (other, _) = member_on(&servers, Duration::ZERO);
        let next: GroupConsumer = config.create_with_context(other).unwrap();
        next.subscribe(&["orders"]).unwrap();
        failed(&next);
        std::mem::forget(next);
    }

    #[tokio::test]
    async fn librdkafka_takes_the_limits_of_the_settings() {
        let (member, _consumer) = member(Duration::ZERO);
        let config = member.config();
        assert_eq!(config.get("max.poll.interval.ms"), Some("300300"));
        assert_eq!(config.get("session.timeout.ms"), Some("45000"));
        assert_eq!(config.get("enable.auto.offset.store"), Some("false"));
        assert_eq!(config.get("auto.offset.reset"), Some("earliest"));
    }
}
