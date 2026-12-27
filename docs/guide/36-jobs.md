# Background jobs

The module `oxbloom_messaging::jobs` runs work in the background on RabbitMQ. An application enqueues a typed value, a worker runs a handler for it, and a failed run is tried again after a growing delay. After the last attempt the job is kept in a dead-letter queue. This is module M6b. It builds on [AMQP messaging](35-amqp.md), and the decisions are in [ADR 0105](../adr/0105-jobs.md). The public items are in the [API reference](../API.md#421-oxbloom-messaging).

Jobs need the same broker as the listeners: **with `amqp.declare = true`, the default, RabbitMQ 4 is required.**

## Adding it

The crate and boot features are those of AMQP. There is no feature of its own.

```toml
# Cargo.toml
oxbloom-boot = { version = "0.1", features = ["amqp"] }           # add "metrics" for the job meters
oxbloom-messaging = { version = "0.1", features = ["amqp"] }      # `Job`, `Jobs` and `#[job_handlers]`
serde = { version = "1", features = ["derive"] }
```

`AmqpAutoConfiguration` registers a `Jobs` bean when the `amqp` table exists, unless the application registered one. The job handlers run in the `ListenerContainer` of the listeners.

## Defining a job

A job is a serializable value. Its type says which queue it goes to and how often it may run.

```rust
use oxbloom_messaging::jobs::Job;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Job)]
#[job(queue = "mail", attempts = 5)]
struct SendWelcomeMail {
    user_id: u64,
}
```

- `queue` is required. It must not be empty or end in `.dlq`.
- `attempts` counts all runs, the first one included. It is at least 1, and the default is 5.

The queue and the attempts are on the job type, not on the handler. A process that only enqueues therefore needs no handler. Use one job type per queue.

When the queue name is only known at run time, implement the trait by hand:

```rust
impl Job for Cleanup {
    fn queue() -> String {
        // Set once per deployment, so every process of it gives the same name.
        let env = std::env::var("DEPLOY_ENV").unwrap_or_else(|_| "dev".into());
        format!("cleanup-{env}")
    }
    // `attempts` has a default of 5.
}
```

**`queue()` must return the same name on every call, in every process of the application and after a restart.** Take the name from something stable, such as a tenant or an environment, never from a process id, the time or a random value. Otherwise the workers listen on another queue than the one the jobs were published to, and the waiting jobs stay there.

A hand-written `attempts` of 0 counts as 1.

## Enqueuing

A component takes `Arc<Jobs>` in its constructor.

```rust
jobs.enqueue(&SendWelcomeMail { user_id }).await?;
```

`enqueue` publishes to the job's queue with the guarantees of [`RabbitTemplate::publish`](35-amqp.md#publishing): persistent JSON, confirmed by the broker, `mandatory`, no retry and no buffer. It returns `Ok` only when the broker took the job. After `AmqpError::Timeout` the job may still have arrived.

With `amqp.declare`, the first `enqueue` of a job type in a process declares the queues of that type, on a short connection of its own. When the job's queue was deleted later, that `enqueue` fails with `Unroutable`, and the next one declares again.

## Handling

`#[job_handlers]` on an `impl` block turns its `#[job_handler]` methods into job handlers.

```rust
use std::sync::Arc;
use oxbloom_messaging::amqp::AmqpListeners;
use oxbloom_messaging::jobs::JobContext;
use oxbloom_messaging::job_handlers;

#[component]
struct Mailer;

#[job_handlers]
impl Mailer {
    #[job_handler(concurrency = 4)]
    async fn send(&self, job: SendWelcomeMail, context: JobContext) -> Result<(), MailError> {
        println!("run {} of {}", context.attempt(), context.attempts());
        Ok(())
    }
}

// In `configure`:
builder
    .component::<Mailer>()
    .provides(|m: Arc<Mailer>| -> Arc<dyn AmqpListeners> { m })
```

A method is `async`, takes `&self`, the job by value and optionally a `JobContext`, and returns `Result<(), E>` with `E: Display`. The only key is `concurrency` (default 1), the number of jobs of this handler that run at once.

- `Ok` acknowledges the job.
- An `Err` or a panic is a failed run. **Every `Err` of a `#[job_handler]` method is retried**, also an `Err(HandlerError::Decode)`, because the attribute keeps only the text of the error.
- A body that is not the job type goes to the dead-letter queue at once. The method does not run.
- The text of the error is logged with the listener name, so it must not contain a secret or the job.

A type cannot have both `#[amqp_listeners]` and `#[job_handlers]`, because both implement `AmqpListeners`. Use two types. Two handlers or listeners of one application on one queue fail the startup.

Without the attributes, `Listener::job` makes the same listener from a closure. Its closure returns `HandlerError` itself, so there `HandlerError::Decode` dead-letters the job at once.

## Retries and delays

A failed job with attempts left is published to a **wait queue** with the next attempt number. The broker keeps it there for the delay and then gives it back to the job's queue. The wait survives a restart of the application.

```toml
# application.toml
[amqp.jobs]
retry-delays = ["10s", "1m", "10m", "1h"]   # the default
```

The n-th failed run waits the n-th value, and the last value repeats. The list must not be empty, and each value is 1 ms to 4294967295 ms. The delays are the same for all job types.

The original job is acknowledged only after the broker confirmed the publish to the wait queue. **When that publish fails, the worker holds the job and publishes again**, after pauses that grow from 200 ms to 30 s. The handler does not run again for this. The held job keeps its concurrency slot, so with `concurrency = 1` the queue stops meanwhile. The hold ends when a publish succeeds, when the application stops, or when the broker takes the delivery back (a lost connection, or the broker's consumer timeout of 30 minutes by default). In the last two cases the job comes again with the same attempt number. A warning is logged for each failed publish. Health does not turn `DOWN` for a held job.

A retry publish that times out may still have arrived. The worker publishes again, so several copies of the job can wait, and each of them runs.

**The consumer timeout is not limited to the job that reached it.** The broker closes the channel, and all listeners and job handlers of the application reconnect. No failure is needed for this: a prefetched job waits unacknowledged behind the running ones, and `amqp.prefetch` is 10 by default. With `concurrency = 1`, jobs that take more than about 3 minutes can therefore reach the timeout. For long jobs, set a low `amqp.prefetch`, such as 1; it is raised to `concurrency` where it is lower, and it applies to all listeners. A single run that takes longer than the timeout hits it with any prefetch. See [AMQP messaging](35-amqp.md).

The attempt number travels in the header `x-oxbloom-attempt`. A message without a usable header is attempt 1. The retried message carries only this header: headers that the producer set are not kept.

## Delivery

**Delivery is at least once, so a handler must tolerate a repeat.**

- A crash between the retry publish and the acknowledgement runs the job twice.
- A job comes again after a lost connection, a crash or a shutdown. Such a redelivery does not raise the attempt number, so a job can run more often than `attempts`.
- The broker's delivery limit (20 by default for a quorum queue) ends a job that is redelivered again and again in `<queue>.dlq`.
- A retried job is delivered behind later ones, so jobs have no guaranteed order.

Recovery, startup and shutdown are [those of the listeners](35-amqp.md#startup-and-shutdown). At stop, running jobs have up to `amqp.shutdown-timeout`; a job that is cut off comes again.

## Dead letters

A job goes to `<queue>.dlq` after its last failed run, or at once when its body is not a job. Without a listener on that queue the jobs stay there. The queue has no length or delivery limit, so watch it.

Oxbloom has no call to run dead jobs again. After you have fixed the cause, a listener on the dead-letter queue can do it. **Deploy it for that one run only, and remove it afterwards:**

```rust
#[amqp_listener(queue = "mail.dlq")]
async fn again(&self, job: SendWelcomeMail) -> Result<(), AmqpError> {
    self.jobs.enqueue(&job).await   // starts at attempt 1
}
```

Left in place, this listener makes endless loops:

- A job that still fails uses up its attempts, returns to `mail.dlq`, is enqueued again at attempt 1 and runs forever.
- A body that is not a `SendWelcomeMail` fails in the listener on `mail.dlq` itself. A message that fails on a dead-letter queue is put back, so it is delivered again and again. Remove such messages by hand.

A job that you move by hand from `mail.dlq` to `mail` keeps its `x-oxbloom-attempt` header. It gets one run, and when that run fails it is dead again.

## Queue names

| Queue | Holds |
|---|---|
| `<queue>` | Jobs that wait for a worker. |
| `<queue>.dlq` | Dead jobs. |
| `<queue>.retry.<milliseconds>` | Jobs that wait for a retry, one queue per distinct delay. |

All names must fit in 255 bytes. `jobs::wait_queue_name` gives the name of a wait queue.

All are durable quorum queues. A wait queue has `x-message-ttl`, dead-letters at least once through the default exchange back to `<queue>`, and has `x-overflow = reject-publish`.

A process with handlers declares at startup and again after each reconnect. A process that only enqueues declares a type's queues before its first `enqueue` of it.

**Changing `amqp.jobs.retry-delays` adds new wait queues and leaves the old ones.** The delay is in the name, so a new setting never clashes with an existing queue. Jobs in an old wait queue still come back after the old delay. Oxbloom deletes no queue; remove the old ones by hand when they are empty.

**Do not delete a wait queue while the application runs.** Its publishes then fail, and failed jobs are held until a reconnect declares the queue again.

## Without declarations

With `amqp.declare = false` nothing is declared, and the operator creates the queues with the names above. Give each wait queue the arguments of [Queue names](#queue-names): a message TTL equal to the delay and a dead-letter rule back to the job queue. A missing wait queue makes the retry publish fail, so the job is held. **Without a dead-letter rule on the job queue, a job is dropped after its last attempt.**

## Metrics

With the boot features `amqp` and `metrics` and a `MeterRegistry` bean, as of `MetricsAutoConfiguration`, the container of boot records:

| Meter | Tags | Meaning |
|---|---|---|
| `oxbloom.jobs` (counter) | `queue`, `outcome` | Settled deliveries. |
| `oxbloom.jobs.duration` (timer) | `queue` | The time of each run. |

The outcomes are `success`, `retry` (failed, and now on a wait queue), `dead` (the last run failed) and `invalid` (the body is not a job; nothing ran). The counts are per handled delivery, not per job: **a job that is delivered again, because an acknowledgement was lost, can count twice.** A held or abandoned job is not counted until it is settled.

A `ListenerContainer` that the application registers itself records nothing unless the application calls `with_meters` on it (feature `metrics` of `oxbloom-messaging`).

## Testing

`TestRabbit::job_queue` gives a unique queue name and, on `close`, deletes the queue, its dead-letter queue and the wait queues of the delays it was given. A derived job has a fixed queue name, so a test implements `Job` by hand with the generated name, and sets the same delays in the configuration.

```rust
let broker = TestRabbit::from_env();
let delays = [Duration::from_millis(50)];
let queue = broker.job_queue("mail", &delays);
let config = format!("{}[amqp.jobs]\nretry-delays = [\"50ms\"]", broker.config_snippet());
// ... run the application, enqueue, assert ...
broker.close().await;
```

`make test-db` runs the `amqp_conformance_*` tests, the job tests included, against a real RabbitMQ.

## Not in this slice

Running a job at a set time or after a delay chosen by the caller, the status or result of a job, delays per job type, a queue backed by a database or another broker, and a job API for dead jobs. Jobs run on AMQP only; [Kafka messaging](37-kafka.md) has no jobs.
