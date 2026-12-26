//! Topics on the test cluster (`OXBLOOM_TEST_KAFKA_SERVERS`): made with unique names, read back
//! and deleted.
//!
//! Its own module file, so that tests without `amqp` can use it: `#[path]`-include it.

// Each test binary uses a part of this module.
#![allow(dead_code)]

use std::ffi::CStr;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rdkafka::ClientConfig;
use rdkafka::admin::{
    AdminClient, AdminOptions, AlterConfig, NewTopic, ResourceSpecifier, TopicReplication,
};
use rdkafka::bindings::{self, rd_kafka_headers_t, rd_kafka_resp_err_t};
use rdkafka::client::DefaultClientContext;
use rdkafka::consumer::{BaseConsumer, Consumer};
use rdkafka::message::{BorrowedHeaders, Message, OwnedHeaders, OwnedMessage};
use rdkafka::producer::{FutureProducer, FutureRecord};
use rdkafka::{Offset, TopicPartitionList};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

/// How long the cluster gets for one request of a test.
const TIMEOUT: Duration = Duration::from_secs(20);

/// The plaintext listener of the test cluster, from `OXBLOOM_TEST_KAFKA_SERVERS`.
pub fn servers() -> String {
    std::env::var("OXBLOOM_TEST_KAFKA_SERVERS").expect("OXBLOOM_TEST_KAFKA_SERVERS is not set")
}

/// A topic name that no other test and no other run uses. It creates nothing.
pub fn unique_topic() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("oxbloom-test-{}-{nanos}-{number}", std::process::id())
}

fn config() -> ClientConfig {
    let mut config = ClientConfig::new();
    config.set("bootstrap.servers", servers());
    config
}

fn admin() -> AdminClient<DefaultClientContext> {
    config().create().unwrap()
}

/// A consumer that reads assigned partitions and commits nothing.
fn reader() -> BaseConsumer {
    config()
        .set("group.id", unique_topic())
        .set("enable.auto.commit", "false")
        .create()
        .unwrap()
}

/// A topic of the test's own. [`Topic::delete`] removes it.
pub struct Topic {
    pub name: String,
    partitions: i32,
}

impl Topic {
    /// Creates a topic with a unique name and `partitions` partitions.
    pub async fn create(partitions: i32) -> Self {
        Self::create_with(partitions, &[]).await
    }

    /// Creates a topic with the topic configuration `config`.
    pub async fn create_with(partitions: i32, config: &[(&str, &str)]) -> Self {
        Self::create_named(unique_topic(), partitions, config).await
    }

    /// Creates the topic `name`.
    pub async fn create_named(name: String, partitions: i32, config: &[(&str, &str)]) -> Self {
        let mut topic = NewTopic::new(&name, partitions, TopicReplication::Fixed(1));
        for (key, value) in config {
            topic = topic.set(key, value);
        }
        let options = AdminOptions::new().operation_timeout(Some(TIMEOUT));
        for result in admin().create_topics([&topic], &options).await.unwrap() {
            result.unwrap();
        }
        Self { name, partitions }
    }

    /// A topic with one partition that the tested code created or will create.
    pub fn declared(name: String) -> Self {
        let partitions = 1;
        Self { name, partitions }
    }

    /// Publishes a record with any key, body and headers to partition 0. The body is compressed,
    /// so it may be larger than the topic takes.
    pub async fn publish_bytes(
        &self,
        key: Option<&[u8]>,
        body: Option<&[u8]>,
        headers: OwnedHeaders,
    ) {
        let producer: FutureProducer = config()
            .set("message.max.bytes", "50000000")
            .set("compression.type", "zstd")
            .create()
            .unwrap();
        let mut record = FutureRecord::<[u8], [u8]>::to(&self.name).partition(0);
        (record.key, record.payload) = (key, body);
        producer
            .send(record.headers(headers), TIMEOUT)
            .await
            .unwrap();
    }

    /// Publishes `body` to `partition`.
    pub async fn publish_to(&self, partition: i32, body: &str) {
        let producer: FutureProducer = config().create().unwrap();
        let record = FutureRecord::<(), _>::to(&self.name)
            .partition(partition)
            .payload(body);
        producer.send(record, TIMEOUT).await.unwrap();
    }

    /// Every record of the topic, partition by partition.
    pub fn records(&self) -> Vec<OwnedMessage> {
        let consumer = reader();
        let mut assignment = TopicPartitionList::new();
        let mut left = 0;
        for partition in 0..self.partitions {
            assignment
                .add_partition_offset(&self.name, partition, Offset::Beginning)
                .unwrap();
            let (low, high) = consumer
                .fetch_watermarks(&self.name, partition, TIMEOUT)
                .unwrap();
            left += high - low;
        }
        consumer.assign(&assignment).unwrap();
        let deadline = Instant::now() + TIMEOUT;
        let mut records = Vec::new();
        while left > 0 {
            assert!(Instant::now() < deadline, "{left} records did not arrive");
            if let Some(message) = consumer.poll(Duration::from_millis(100)) {
                records.push(message.unwrap().detach());
                left -= 1;
            }
        }
        records.sort_by_key(|record| (record.partition(), record.offset()));
        records
    }

    pub async fn delete(self) {
        let options = AdminOptions::new();
        let _ = admin().delete_topics(&[&self.name], &options).await;
    }
}

/// Whether the cluster has a topic named `name`. It asks for all topics, so that the question
/// cannot create one.
pub fn topic_exists(name: &str) -> bool {
    let metadata = reader().fetch_metadata(None, TIMEOUT).unwrap();
    metadata.topics().iter().any(|topic| topic.name() == name)
}

/// How many partitions the topic `name` has.
pub fn partitions(name: &str) -> usize {
    let metadata = reader().fetch_metadata(Some(name), TIMEOUT).unwrap();
    metadata.topics()[0].partitions().len()
}

/// The value of `key` in the configuration of the topic `name`.
pub async fn topic_config(name: &str, key: &str) -> String {
    let described = admin()
        .describe_configs([&ResourceSpecifier::Topic(name)], &AdminOptions::new())
        .await
        .unwrap()
        .remove(0)
        .unwrap();
    described.get(key).unwrap().value.clone().unwrap()
}

/// Sets the configuration of the topic `name` to `value` for `key` and the default for the rest.
pub async fn set_topic_config(name: &str, key: &str, value: &str) {
    let config = AlterConfig::new(ResourceSpecifier::Topic(name)).set(key, value);
    for result in admin()
        .alter_configs([&config], &AdminOptions::new())
        .await
        .unwrap()
    {
        result.unwrap();
    }
}

/// The name and the value of a header.
pub type RawHeader = (Vec<u8>, Option<Vec<u8>>);

/// `rdkafka` hands out headers as references that are the pointer of `librdkafka`.
fn native(headers: &OwnedHeaders) -> *mut rd_kafka_headers_t {
    ptr::from_ref::<BorrowedHeaders>(headers.as_borrowed())
        .cast_mut()
        .cast()
}

/// Headers with any bytes as their names, which `rdkafka` offers only for UTF-8.
pub fn raw_headers(headers: &[RawHeader]) -> OwnedHeaders {
    let made = OwnedHeaders::new();
    for (name, value) in headers {
        let (bytes, length) = match value {
            Some(value) => (value.as_ptr(), value.len()),
            None => (ptr::null(), 0),
        };
        // SAFETY: the pointers and lengths are of live slices, which are copied, and `made` is
        // alive and used by this thread alone.
        let error = unsafe {
            bindings::rd_kafka_header_add(
                native(&made),
                name.as_ptr().cast(),
                name.len() as isize,
                bytes.cast(),
                length as isize,
            )
        };
        assert_eq!(error, rd_kafka_resp_err_t::RD_KAFKA_RESP_ERR_NO_ERROR);
    }
    made
}

/// The headers of `record` in their order, byte for byte.
pub fn headers_of(record: &OwnedMessage) -> Vec<RawHeader> {
    let Some(headers) = record.headers() else {
        return Vec::new();
    };
    let mut read = Vec::new();
    loop {
        let (mut name, mut value, mut length) = (ptr::null(), ptr::null(), 0);
        // SAFETY: `headers` is alive, and an index past the end is answered with an error.
        let error = unsafe {
            bindings::rd_kafka_header_get_all(
                native(headers),
                read.len(),
                &mut name,
                &mut value,
                &mut length,
            )
        };
        if error != rd_kafka_resp_err_t::RD_KAFKA_RESP_ERR_NO_ERROR {
            return read;
        }
        // SAFETY: without an error both belong to `headers`: a C string and `length` bytes.
        read.push(unsafe {
            let value = (!value.is_null())
                .then(|| std::slice::from_raw_parts(value.cast::<u8>(), length).to_vec());
            (CStr::from_ptr(name).to_bytes().to_vec(), value)
        });
    }
}

/// Deletes topics that the tested code created.
pub async fn delete_topics(names: &[String]) {
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let _ = admin().delete_topics(&names, &AdminOptions::new()).await;
}

/// The address that the listener `PROXIED` of the test cluster gives its clients, and behind
/// it a proxy to that listener. While it is cut, the cluster is away for those clients.
pub struct Proxy {
    /// Accepts, and holds the connections; dropping it ends them.
    running: JoinSet<()>,
}

impl Proxy {
    pub const ADDRESS: &str = "127.0.0.1:59096";
    const LISTENER: &str = "127.0.0.1:59095";

    pub async fn start() -> Self {
        let mut proxy = Self {
            running: JoinSet::new(),
        };
        proxy.resume().await;
        proxy
    }

    /// Ends every connection and refuses new ones.
    pub async fn cut(&mut self) {
        self.running.shutdown().await;
    }

    pub async fn resume(&mut self) {
        let listener = TcpListener::bind(Self::ADDRESS).await.unwrap();
        self.running.spawn(async move {
            let mut connections = JoinSet::new();
            while let Ok((mut client, _)) = listener.accept().await {
                connections.spawn(async move {
                    let mut broker = TcpStream::connect(Self::LISTENER).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut broker).await;
                });
            }
        });
    }
}
