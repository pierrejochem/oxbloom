# Kafka messaging

The crate `oxbloom-messaging` publishes records to Apache Kafka and consumes them with annotated methods. Oxbloom runs the consumer groups, keeps failed records and reports health. This is module M6c. The decisions are in [ADR 0106](../adr/0106-kafka.md) and the public items are in the [API reference](../API.md#421-oxbloom-messaging).

The client is `librdkafka`, through [`rdkafka`](https://docs.rs/rdkafka), with OpenSSL for TLS. The tests ran against Apache Kafka 4.3.2. Kafka and [AMQP](35-amqp.md) are independent features, and an application can use both.

## Adding it

```toml
# Cargo.toml
oxbloom-boot = { version = "0.1", features = ["kafka"] }          # add "ssl" for `kafka.ssl-bundle`, "actuator" for health
oxbloom-messaging = { version = "0.1", features = ["kafka"] }     # for the attributes and `KafkaTemplate`
```

```toml
# application.toml
[kafka]
bootstrap-servers = "broker-1:9092,broker-2:9092"
group-id = "shop"
```

Register the auto-configuration with `auto_configurations(oxbloom_boot::auto_configurations())`, or by itself with `.auto_configuration::<KafkaAutoConfiguration>()`. It runs only when the `kafka` table exists. It registers a `KafkaTemplate` bean and, when a component provides listeners, a `ListenerContainer` that runs them.

### Building and updating

The feature `kafka` builds `librdkafka` and OpenSSL from source and links them statically. The build needs a C compiler, `make` and Perl. It is the only feature of Oxbloom that brings OpenSSL.

**A security fix of OpenSSL or `librdkafka` reaches your application only when you update `openssl-src` or `rdkafka-sys` and build and deploy again.** An update of the operating system changes nothing.

## Publishing

A component takes `Arc<KafkaTemplate>` in its constructor. The message is any value that implements `Serialize`.

```rust
use oxbloom_messaging::kafka::{KafkaError, KafkaTemplate};

template.publish("orders", &order).await?;
// Records with the same key go to the same partition, and so stay in order.
template.publish_with_key("orders", "customer-7", &order).await?;
```

The body is JSON. The producer is idempotent and waits for all in-sync replicas (`acks=all`). A call returns `Ok` only after the cluster confirmed the record, and `kafka.publish-timeout` limits the whole call. A publish creates no topic.

| Error | Meaning |
|---|---|
| `UnknownTopic` | The topic does not exist. With a very short `publish-timeout` this can be a `Timeout` instead. |
| `TooLarge` | The client or the cluster does not take the size. |
| `InvalidTopic` | The cluster refuses the topic name. |
| `Timeout` | No confirmation in time. **The record may still have arrived**, so publishing again can store it twice. A dropped `publish` future is the same. |
| `Connect` | No confirmation in time, a broker has refused the TLS or SASL handshake and the producer has had no confirmation yet; or the client cannot be built without TLS. The record may still have arrived. |
| `Tls`, `BundleWithoutTls` | The TLS configuration is unusable. |
| `Publish` | Every other failure. |
| `Serialize` | The value cannot be written as JSON. |

## Listeners

```rust
use std::sync::Arc;
use oxbloom_messaging::kafka::{KafkaListeners, Record};
use oxbloom_messaging::{kafka_listener, kafka_listeners};

#[component]
struct Orders;

#[kafka_listeners]
impl Orders {
    #[kafka_listener(topic = "orders", concurrency = 3)]
    async fn on_order(&self, order: Order) -> Result<(), OrderError> {
        Ok(())
    }

    #[kafka_listener(topic = "audit")]
    async fn audit(&self, order: Order, record: Record) -> Result<(), OrderError> {
        println!("partition {}, offset {}", record.partition(), record.offset());
        Ok(())
    }
}

// In `configure`:
builder
    .component::<Orders>()
    .provides(|o: Arc<Orders>| -> Arc<dyn KafkaListeners> { o })
```

A method is `async`, takes `&self`, the message by value (any `DeserializeOwned`, read from the body as JSON) and optionally a `Record` with the key, the headers, the topic, the partition, the offset and the timestamp. It returns `Result<(), E>` with `E: Display`.

- `topic` is required. Two listeners of one application on one topic fail the startup.
- Listeners need `kafka.group-id`. All listeners of an application are in that group.
- `concurrency` (default 1, at most 1024) is the number of consumers of the listener in the group. Each consumer runs one handler at a time, so it is also the most handlers of the listener that run at once. Kafka gives each partition to one consumer, so more consumers than partitions stay idle. Each consumer is an operating system thread with connections of its own.
- A handler may run for any length of time. The consumer stays in the group meanwhile.
- The text of an error is logged with the listener name, so it must not contain a secret or the message. A decode error is logged with fixed text.
- A listener has no caller, so [method security](25-method-security.md#method-security) rules see an anonymous one.
- A record without a body (a tombstone of a compacted topic) does not decode as JSON and goes to the dead-letter topic.
- `Record::header` returns `None` for a value that is not UTF-8, and the last value when a name repeats. A header name that is not UTF-8 is skipped, but the client library panics while it is skipped. In a build with `panic = "abort"`, `Record::header` then ends the process.

`#[retryable]` of [`oxbloom-tasks`](18-tasks.md#retry) on the method, above `#[kafka_listener]`, retries inside one run. The body then runs again with the same arguments, so it borrows or clones them.

## Delivery, failures and order

**Delivery is at least once.** After a rebalance, a lost connection, a crash or a shutdown a record can come again, so handlers must tolerate a repeat. Topic, partition and offset together identify a record.

The records of one partition run one after another, in order. An offset is committed only after the handler returned `Ok`, or after the cluster confirmed the dead-letter copy. The one exception is a record of a `.dlq` topic that does not decode: it is skipped and committed (see [Dead-letter topics](#dead-letter-topics)). An offset never passes any other record that is not done. Commits go out every second, so after a crash the records of about the last second can run again.

- After an error or a panic the record runs again after `kafka.retry.delay`, up to `kafka.retry.attempts` runs in total. Then it is copied to the dead-letter topic.
- A body that does not decode is copied at once.
- **Retries block the partition.** The records behind a failed record wait, so the order is kept. The other partitions go on.
- A copy that fails is published again after pauses that grow from `kafka.retry.delay` to 30 seconds, or that stay at `kafka.retry.delay` when it is longer. The handler does not run again for it, and the partition waits.
- The runs are counted in memory. After a restart, or on another consumer, a record that is not done starts again with its first run.

### Rebalances

When the members of the group change, partitions move between consumers. A consumer commits what is done before it gives a partition up. A running handler of that partition is waited for, up to `kafka.shutdown-timeout`. After that it is left to finish, its offset is not committed, and **the record runs again on the other consumer, possibly while the first run is still going**. A lost partition, as after an expired session, is not waited for.

**Give a handler a time limit of its own.** Oxbloom sets none, and a consumer runs one handler at a time. A handler that never ends blocks every other partition of its consumer, also after its own partition has moved to another one. Health stays `UP`. At stop it is aborted.

Oxbloom uses the classic group protocol with the `cooperative-sticky` assignment. A client of another kind that shares the group must use a compatible assignment, or give it a group of its own.

### Memory

A consumer pauses a partition only when 500 records or 1 MiB of it are queued, or when a failed record holds it. `librdkafka` also fetches ahead, up to its default `queued.max.messages.kbytes` of 64 MiB for each consumer.

## Dead-letter topics

After the last run a record goes to `<topic>.dlq` with the same key, body and headers. The copy also has the headers `x-oxbloom-original-topic`, `x-oxbloom-original-partition` and `x-oxbloom-original-offset`. It does not have the text of the error. A copy can be there twice, after a rebalance or a restart, or when its confirmation did not arrive in time. A record that already had one of these headers keeps it, and the last one is the newest.

A listener on a topic that ends in `.dlq` consumes a dead-letter topic:

```rust
#[kafka_listener(topic = "orders.dlq")]
async fn failed(&self, order: Order, record: Record) -> Result<(), OrderError> {
    println!("from offset {:?}", record.header("x-oxbloom-original-offset"));
    Ok(())
}
```

Such a topic has no dead-letter topic of its own. A record whose handler fails there runs again until it succeeds, after growing pauses, and its partition waits. A record whose body does not decode there is logged as an error and skipped; it stays stored in the topic.

## Topics

With `kafka.declare = true`, the default, Oxbloom creates for each listener the missing topic `<topic>` and the missing topic `<topic>.dlq`, with 1 partition and the default replication of the cluster. It does so before the runners of the application, so a runner can publish to them on a first deployment. An existing topic is not changed. Create the topics yourself when you need more partitions.

A `.dlq` topic that Oxbloom creates keeps its records without a limit of time or size, so watch its size. It also takes records 64 KiB larger than its topic does, for the added headers. **A copy that an existing `.dlq` topic refuses for its size holds its partition until you raise `max.message.bytes` of the `.dlq` topic.** This can also happen when the limit of the topic is raised later. When only the dead-letter topic has a listener and neither topic exists, the default size of the cluster applies.

With `kafka.declare = false` nothing is created. A missing topic, the `.dlq` topic included, fails the startup when `kafka.connect-on-startup` is true.

A topic name may hold ASCII letters, digits, `.`, `_` and `-`, at most 249 characters with the `.dlq` of the dead-letter topic.

## Startup and shutdown

With `kafka.connect-on-startup = true` an unreachable cluster fails the startup with a report. With `false` the application starts, and the listeners prepare the topics and connect in the background. A wrong key or bundle fails the startup in both cases.

In the background, no listener starts until the topics of all listeners are there. A failure is logged and tried again after pauses that grow from 200 ms to 30 s. With `false` and `kafka.declare` on, an application with listeners still tries to create the topics before its runners, so a cluster that does not answer can hold the startup there for up to `kafka.connect-timeout`.

The listeners start after the web server and join their group after that, which can take some seconds. At stop they start no new handler, wait up to `kafka.shutdown-timeout` for the running ones, commit what is done and leave the group. The handlers that still run are aborted, and their records come again.

The application's [shutdown timeout](05-application-lifecycle.md) (30 seconds by default) is one deadline for all services. **Keep `kafka.shutdown-timeout` below it**, with room for the services that stop later. Boot stops the services one after another. With [AMQP](35-amqp.md) in the same application, `kafka.shutdown-timeout` and `amqp.shutdown-timeout` together should therefore fit in the deadline. Both default to 20 s, which together is more than 30 seconds.

`librdkafka` reconnects by itself after a lost connection. A consumer that ends with a fatal error is replaced, after pauses that grow from 200 ms to 30 s. It leaves the group first. Its old client stays in memory until the process ends, because `librdkafka` cannot close it.

A `ListenerContainer` that the application registers itself gets the same startup and shutdown. Oxbloom then does not collect the `dyn KafkaListeners` beans.

## Configuration

| Key | Default | Meaning |
|---|---|---|
| `kafka.bootstrap-servers` | required | The first brokers to ask, as `host:port`, comma separated. |
| `kafka.group-id` | required with listeners | The consumer group of all listeners. |
| `kafka.tls` | `false` | Encrypt the connections and check the broker's certificate and host name. |
| `kafka.ssl-bundle` | none | An [SSL bundle](16-ssl-bundles.md) with the trust roots or client certificate. Needs `kafka.tls`. |
| `kafka.sasl.mechanism` | none | `plain`, `scram-sha-256` or `scram-sha-512`. |
| `kafka.sasl.username` | none | Required with a mechanism. |
| `kafka.sasl.password` | none | Required with a mechanism. A secret. |
| `kafka.connect-timeout` | `5s` | The limit of the connection check and of each answer of the cluster about topics. |
| `kafka.publish-timeout` | `5s` | A whole publish, the confirmation included. |
| `kafka.connect-on-startup` | `true` | Whether an unreachable cluster fails the startup. |
| `kafka.shutdown-timeout` | `20s` | How long shutdown and a rebalance wait for running handlers. |
| `kafka.declare` | `true` | Whether missing topics are created. |
| `kafka.retry.attempts` | `3` | How often a record runs before it goes to the dead-letter topic, at least 1. |
| `kafka.retry.delay` | `1s` | The pause between two runs. |

An unknown key or a bad value fails the startup and names the key. No other `librdkafka` property can be set.

**TLS.** The vendored OpenSSL finds no system root certificate by itself ([ADR 0106](../adr/0106-kafka.md)). Without a trust store from a bundle, Oxbloom therefore tells `librdkafka` to use the first of the usual system locations that exists. It does not do so when the environment variable `SSL_CERT_FILE` or `SSL_CERT_DIR` is set, which OpenSSL then follows. Cargo sets both for the programs it runs, so `cargo run` and `cargo test` can behave differently from the deployed binary. An image without system certificates needs a bundle or one of the variables.

A bundle with a trust store **replaces** the system roots. The `ssl-bundle` key needs the boot feature `ssl`. The bundle is read once, so **a new trust store or a rotated client certificate needs a restart**.

**SASL** without `kafka.tls` is accepted and logs a warning. With `plain` the password itself is then sent unencrypted. There is no Kerberos (GSSAPI) and no OAuth.

## Health

With the boot feature `actuator` the health report has the component `kafka`. It is `UP` only when the cluster answers a metadata request within `kafka.connect-timeout` and every consumer of the listeners has joined the group. A consumer without a partition counts as joined. See [Actuator](17-actuator.md#actuator).

## Logs

No password, key or record body appears in a log line, an error or `Debug` output of Oxbloom. Events use the target `oxbloom::kafka`. The lines of `librdkafka` use the target `librdkafka`; Oxbloom takes the SASL password out of them, but they can name brokers, users or topics. Set `logging.level.librdkafka` if that is not acceptable.

## Testing

`TestKafka` of `oxbloom-test` (feature `kafka`) reads `OXBLOOM_TEST_KAFKA_SERVERS` and gives unique topic and group names. `close` deletes those topics, their `.dlq` topics and those groups. Call it after the listeners have stopped. It reaches the cluster without TLS and SASL.

```rust
use oxbloom_boot::KafkaAutoConfiguration;
use oxbloom_messaging::kafka::KafkaTemplate;
use oxbloom_test::{ContextRunner, TestKafka};

let kafka = TestKafka::from_env();
ContextRunner::new()
    .config_str(format!("{}group-id = \"{}\"\n", kafka.config_snippet(), kafka.group()))
    .auto_configuration::<KafkaAutoConfiguration>()
    .run(|view| assert!(view.contains::<KafkaTemplate>()))
    .await;
kafka.close().await;
```

A listener names its topic in the attribute, so a test with a generated topic builds a `Listener` with `Listener::new`. `Record::new` makes a record for the test of a handler without a cluster.

`make test-db` starts a Kafka with the other test servers and runs the `kafka_conformance_*` tests.

## Not in this slice

Transactions and exactly-once, batch listeners, delayed retries through retry topics, jobs on Kafka, a schema registry or formats other than JSON, metrics, trace propagation, Kerberos and OAuth, several named clusters and topic names from configuration. For work that is retried after a delay, use [background jobs](36-jobs.md).
