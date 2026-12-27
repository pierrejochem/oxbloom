# AMQP messaging

The crate `oxbloom-messaging` publishes messages to RabbitMQ and consumes them with annotated methods. Oxbloom makes the connections, recovers them, keeps failed messages and reports health. This is module M6a. The decisions are in [ADR 0104](../adr/0104-amqp.md) and the public items are in the [API reference](../API.md#421-oxbloom-messaging).

The broker protocol is AMQP 0-9-1 on [`lapin`](https://docs.rs/lapin), with rustls and `aws-lc-rs` for TLS. **With `amqp.declare = true`, the default, RabbitMQ 4 is required.** The tests ran against RabbitMQ 4.4.2.

## Adding it

```toml
# Cargo.toml
oxbloom-boot = { version = "0.1", features = ["amqp"] }           # add "ssl" for `amqp.ssl-bundle`, "actuator" for health
oxbloom-messaging = { version = "0.1", features = ["amqp"] }      # for the attributes and `RabbitTemplate`
```

```toml
# application.toml
[amqp]
url = "amqp://app:secret@broker:5672/%2f"
```

Register the auto-configuration with `auto_configurations(oxbloom_boot::auto_configurations())`, or by itself with `.auto_configuration::<AmqpAutoConfiguration>()`. It runs only when the `amqp` table exists. It registers a `RabbitTemplate` bean and, when a component provides listeners, a `ListenerContainer` that runs them.

## Publishing

A component takes `Arc<RabbitTemplate>` in its constructor. The message is any value that implements `Serialize`.

```rust
use oxbloom_messaging::amqp::{AmqpError, RabbitTemplate};

// Through the default exchange to the queue `orders`.
template.publish("orders", &order).await?;
// To an exchange with a routing key.
template.publish_to("events", "order.placed", &order).await?;
```

Messages are JSON, persistent, with the content type `application/json`. A call returns `Ok` only after the broker confirmed the message. It does not retry and does not buffer, and `amqp.publish-timeout` limits the whole call. At most 8 publishes wait for a confirmation at once; more of them wait for a free channel.

| Error | Meaning |
|---|---|
| `Unroutable` | No queue receives the message. |
| `Rejected` | The broker refused it, as a full queue does. |
| `Timeout` | No answer in time. **The message may still have arrived**, so publishing again can deliver it twice. A dropped `publish` future is the same. |
| `Publish` | The channel or connection failed, the exchange does not exist, or a name is longer than 255 bytes. |
| `Connect`, `InvalidUrl`, `Tls`, `BundleWithoutTls` | No connection could be made. |
| `Serialize` | The value cannot be written as JSON. |

A publish to a queue that nobody declared yet is `Unroutable`. This happens with a queue of another application that never started. With `amqp.declare` on and the broker reachable, an application declares the queues of its own listeners before its runners, so a runner can publish to them on a first deployment.

## Listeners

```rust
use std::sync::Arc;
use oxbloom_messaging::amqp::{AmqpListeners, Delivery};
use oxbloom_messaging::{amqp_listener, amqp_listeners};

#[component]
struct Orders;

#[amqp_listeners]
impl Orders {
    #[amqp_listener(queue = "orders", concurrency = 4)]
    async fn on_order(&self, order: Order) -> Result<(), OrderError> {
        Ok(())
    }

    #[amqp_listener(queue = "audit", exchange = "events", routing_key = "order.*")]
    async fn audit(&self, order: Order, delivery: Delivery) -> Result<(), OrderError> {
        println!("{} (again: {})", delivery.routing_key(), delivery.redelivered());
        Ok(())
    }
}

// In `configure`:
builder
    .component::<Orders>()
    .provides(|o: Arc<Orders>| -> Arc<dyn AmqpListeners> { o })
```

A method is `async`, takes `&self`, the message by value (any `DeserializeOwned`, read from the body as JSON) and optionally a `Delivery` with the headers, the routing key, the exchange and the redelivered flag. It returns `Result<(), E>` with `E: Display`.

- `queue` is required. `concurrency` (default 1) is how many messages of the listener run at once. With 1, the order of the queue is kept as long as no message comes again.
- `exchange` and `routing_key`, both or neither, also bind the queue to a durable topic exchange.
- `Ok` acknowledges. An `Err`, a panic or a body that does not decode rejects the message without requeue, so it goes to the dead-letter queue.
- The text of the error is logged with the listener name, so it must not contain a secret or the message. A decode error is logged with fixed text.
- A listener has no caller, so [method security](25-method-security.md#method-security) rules see an anonymous one.
- Two listeners of one application on one queue fail the startup.

`#[retryable]` of [`oxbloom-tasks`](18-tasks.md#retry) on the method, above `#[amqp_listener]`, retries in the process before the message is rejected. The body then runs again with the same arguments, so it borrows or clones them.

## Delivery

**Delivery is at least once.** After a lost connection, a crash or a shutdown a message can come again, so handlers must tolerate a repeat.

When a connection, a channel or a consumer is lost, or a queue is deleted, the container reconnects all listeners after pauses that grow from 200 ms to 30 s, declares again and subscribes again, until the application stops. An acknowledgement for the lost connection is dropped.

Three consequences matter:

- **All listeners subscribe together.** One queue that cannot be subscribed keeps every listener of the application unsubscribed. A queue that exists but may not be read (missing permission, or another client's exclusive consumer) is noticed late: queues of listeners before it have already received messages, which come back as counted redeliveries on every attempt. Such messages can reach the delivery limit.
- **Redeliveries count toward the delivery limit of the broker** (20 by default for a quorum queue). This includes redeliveries after lost connections, also of messages that were only prefetched next to one that crashed the process.
- **Slow handlers need a low `amqp.prefetch`.** A prefetched message waits unacknowledged, and the broker's consumer timeout (30 minutes by default) closes the channel of a consumer that holds one longer.

## Queues and dead letters

With `amqp.declare = true`, each listener gets a durable quorum queue `<queue>` and a durable quorum queue `<queue>.dlq`. A rejected message moves to `<queue>.dlq` with at-least-once dead-lettering: the source queue keeps it until the dead-letter queue has confirmed it. If `<queue>.dlq` is missing, rejected messages are kept, but the broker retries only about every 3 minutes.

A listener on a queue whose name ends in `.dlq` consumes a dead-letter queue. Nothing further is declared for it, and a failed message is put back after a second.

```rust
#[amqp_listener(queue = "orders.dlq")]
async fn failed(&self, order: Order) -> Result<(), OrderError> {
    Ok(())
}
```

A `.dlq` queue that Oxbloom declares has **no delivery limit**, so that a message is not dropped there. RabbitMQ advises against queues without a limit, so watch their length.

A queue or exchange that already exists with other arguments is refused by the broker. Remove it by hand, or set `amqp.declare = false`. With `connect-on-startup = true` this fails the startup; found later, it is logged, health stays `DOWN` and it is tried again.

With `amqp.declare = false` nothing is declared and the broker's setup decides what happens to a rejected message. **Without a dead-letter rule a failed message is dropped.** A listener on a `.dlq` queue still puts a failed message back. Redeliveries that the broker counts, as after a lost connection, a crash or a shutdown, use up the delivery limit of that queue, and the broker then drops the message (unless the queue has a dead-letter rule). A put-back by the listener did not count on RabbitMQ 4.4.2; other versions may differ. Set the `x-delivery-limit` of the queue to `-1`.

## Startup and shutdown

With `connect-on-startup = true` an unreachable broker fails the startup with a report. With `false` the application starts and the listeners connect in the background. A wrong URL, key or bundle fails the startup in both cases.

With `false` and `amqp.declare` on, an application with listeners still tries to declare before its runners and the web server start. A broker that does not answer can hold the startup there for up to `amqp.connect-timeout`.

`amqp.connect-on-startup` also decides whether a failed declaration stops the boot, for a `ListenerContainer` that the application registers itself too. With such a container, Oxbloom does not collect the `dyn AmqpListeners` beans: the container consumes only for the listeners it was built with.

The listeners start after the web server and stop before it. At stop they take no new message and wait up to `amqp.shutdown-timeout` for the running handlers; the rest are aborted. Prefetched messages that no handler started stay held by this process until then. Everything unacknowledged is delivered again.

The application's [shutdown timeout](05-application-lifecycle.md) (30 seconds by default) is one deadline for all services. **Keep `amqp.shutdown-timeout` below it**, with room for the services that stop later. When the shared deadline ends first, boot abandons the stop.

## Configuration

| Key | Default | Meaning |
|---|---|---|
| `amqp.url` | required | `amqp://` or `amqps://`, with optional user, password and virtual host. A secret. Percent-encode special characters. |
| `amqp.ssl-bundle` | none | An [SSL bundle](16-ssl-bundles.md) with the trust roots or client certificate. Needs `amqps://`. |
| `amqp.connect-timeout` | `5s` | One connection attempt: TCP, TLS and the AMQP handshake. Also the limit of each answer of the broker. |
| `amqp.publish-timeout` | `5s` | A whole publish, the confirmation included. |
| `amqp.heartbeat` | `30s` | The AMQP heartbeat, 1 to 65535 seconds. |
| `amqp.connect-on-startup` | `true` | Whether an unreachable broker fails the startup. |
| `amqp.prefetch` | `10` | Unacknowledged messages per consumer; raised to `concurrency` when lower. |
| `amqp.shutdown-timeout` | `20s` | How long shutdown waits for running handlers. |
| `amqp.declare` | `true` | Whether queues, exchanges and bindings are declared. |

An unknown key or a bad value fails the startup and names the key.

**TLS.** An `amqps://` URL trusts the platform root certificates. A bundle with a trust store **replaces** them: only the bundle's store is trusted. The trust store is read once, so a reload changes only the client identity. The `ssl-bundle` key needs the boot feature `ssl`.

## Health

With the boot feature `actuator` the health report has the component `rabbit`. It is `UP` only when the publisher is connected and every listener is subscribed. A publisher connection that is lost without a close from the other side is noticed only by the heartbeat, so health can stay `UP` for about two `amqp.heartbeat` intervals. See [Actuator](17-actuator.md#actuator).

## Logs

No URL, password, message body or header value appears in a log line, an error or `Debug` output of Oxbloom. Events use the target `oxbloom::amqp`. `lapin` itself logs error texts of the broker at `error` level, which can name the user, the virtual host or a queue. Set `logging.level.lapin` if that is not acceptable.

## Testing

`TestRabbit` of `oxbloom-test` (feature `amqp`) reads `OXBLOOM_TEST_AMQP_URL`, gives unique queue names and deletes them on `close`.

```rust
use oxbloom_boot::AmqpAutoConfiguration;
use oxbloom_messaging::amqp::RabbitTemplate;
use oxbloom_test::{ContextRunner, TestRabbit};

let broker = TestRabbit::from_env();
ContextRunner::new()
    .config_str(broker.config_snippet())
    .auto_configuration::<AmqpAutoConfiguration>()
    .run(|view| assert!(view.contains::<RabbitTemplate>()))
    .await;
broker.close().await;
```

`make test-db` starts a RabbitMQ with the other test servers and runs the `amqp_conformance_*` tests.

## Not in this slice

Request and reply, AMQP transactions, streams, several named connections, delayed retries and metrics for listeners, trace propagation and queue names from configuration. For work that is retried after a delay, use [background jobs](36-jobs.md). For Apache Kafka, see [Kafka messaging](37-kafka.md).
