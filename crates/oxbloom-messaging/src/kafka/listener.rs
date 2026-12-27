//! [`Listener`], what its handler receives ([`Record`]) and returns ([`HandlerError`]), and
//! [`KafkaListeners`], the source of an application's listeners.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::Arc;

use rdkafka::Timestamp;
use rdkafka::message::{Headers, Message, OwnedMessage};

pub use crate::handler::HandlerError;

type HandlerFuture = Pin<Box<dyn Future<Output = Result<(), HandlerError>> + Send>>;

/// The function that a listener calls for each record.
pub(crate) type Handler = Arc<dyn Fn(Record) -> HandlerFuture + Send + Sync>;

/// The most consumers of one listener. Each is an OS thread with connections of its own.
const MAX_CONCURRENCY: usize = 1024;

/// A component that has Kafka listeners.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_messaging::kafka::{HandlerError, KafkaListeners, Listener};
///
/// struct Orders;
///
/// impl KafkaListeners for Orders {
///     fn kafka_listeners(self: Arc<Self>) -> Vec<Listener> {
///         vec![Listener::new("Orders::on_order", "orders", move |record| {
///             let orders = self.clone();
///             async move { orders.on_order(record.body()).await }
///         })]
///     }
/// }
///
/// impl Orders {
///     async fn on_order(&self, body: &[u8]) -> Result<(), HandlerError> {
///         println!("an order of {} bytes", body.len());
///         Ok(())
///     }
/// }
///
/// assert_eq!(Arc::new(Orders).kafka_listeners()[0].topic(), "orders");
/// ```
pub trait KafkaListeners: Send + Sync + 'static {
    /// The listeners of this component.
    fn kafka_listeners(self: Arc<Self>) -> Vec<Listener>;
}

/// A record as a handler receives it. A clone shares the content.
///
/// The `Debug` output contains neither the body, the key nor the headers.
///
/// # Examples
///
/// ```
/// use oxbloom_messaging::kafka::Record;
///
/// // For the test of a handler; the other parts are empty.
/// let record = Record::new(br#"{"id":7}"#.to_vec());
/// assert_eq!(record.body(), br#"{"id":7}"#);
/// assert_eq!(record.key(), None);
/// assert!(!format!("{record:?}").contains("id"));
/// ```
#[derive(Clone)]
pub struct Record(Arc<OwnedMessage>);

impl Record {
    /// A record with this body and no topic, key, headers or timestamp, for tests.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::kafka::Record;
    ///
    /// assert_eq!(Record::new(b"42".to_vec()).body(), b"42");
    /// ```
    pub fn new(body: Vec<u8>) -> Self {
        Self::from_message(OwnedMessage::new(
            Some(body),
            None,
            String::new(),
            Timestamp::NotAvailable,
            0,
            0,
            None,
        ))
    }

    pub(crate) fn from_message(message: OwnedMessage) -> Self {
        Self(Arc::new(message))
    }

    /// Everything of it, also what the public methods do not tell apart.
    pub(crate) fn message(&self) -> &OwnedMessage {
        &self.0
    }

    /// The bytes of the record; empty for a record without a body, as a compacted topic has
    /// them to mark a deletion.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::kafka::Record;
    ///
    /// assert_eq!(Record::new(b"42".to_vec()).body().len(), 2);
    /// ```
    pub fn body(&self) -> &[u8] {
        self.0.payload().unwrap_or_default()
    }

    /// The key it was published with, if any.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::kafka::Record;
    ///
    /// assert_eq!(Record::new(Vec::new()).key(), None);
    /// ```
    pub fn key(&self) -> Option<&[u8]> {
        self.0.key()
    }

    /// The header `name`, or `None` when it is missing or not a UTF-8 text. When the name
    /// repeats, the last one counts. The name is case-sensitive.
    ///
    /// A header name that is not UTF-8, which any producer can send, is skipped, but the client
    /// library panics while it is skipped. In a build with `panic = "abort"` this method then
    /// ends the process.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::kafka::Record;
    ///
    /// assert_eq!(Record::new(Vec::new()).header("tenant"), None);
    /// ```
    pub fn header(&self, name: &str) -> Option<&str> {
        let headers = self.0.headers()?;
        let last = (0..headers.count())
            .rev()
            // `rdkafka` panics on a name that is not UTF-8, which any producer can send.
            .filter_map(|index| catch_unwind(AssertUnwindSafe(|| headers.get(index))).ok())
            .find(|header| header.key == name)?;
        std::str::from_utf8(last.value?).ok()
    }

    /// The topic it was read from.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::kafka::Record;
    ///
    /// assert_eq!(Record::new(Vec::new()).topic(), "");
    /// ```
    pub fn topic(&self) -> &str {
        self.0.topic()
    }

    /// The partition it was read from.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::kafka::Record;
    ///
    /// assert_eq!(Record::new(Vec::new()).partition(), 0);
    /// ```
    pub fn partition(&self) -> i32 {
        self.0.partition()
    }

    /// Its position in the partition. Topic, partition and offset together identify a record,
    /// so a handler can notice a repeat by them.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::kafka::Record;
    ///
    /// let record = Record::new(Vec::new());
    /// let id = (record.topic(), record.partition(), record.offset());
    /// assert_eq!(id, ("", 0, 0));
    /// ```
    pub fn offset(&self) -> i64 {
        self.0.offset()
    }

    /// When it was published, or, as the topic is configured, stored: in milliseconds since
    /// the Unix epoch.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::kafka::Record;
    ///
    /// assert_eq!(Record::new(Vec::new()).timestamp(), None);
    /// ```
    pub fn timestamp(&self) -> Option<i64> {
        self.0.timestamp().to_millis()
    }
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Record")
            .field("topic", &self.topic())
            .field("partition", &self.partition())
            .field("offset", &self.offset())
            .finish_non_exhaustive()
    }
}

/// A topic and the function that handles its records.
///
/// A [`ListenerContainer`](super::ListenerContainer) runs it. Delivery is at least once: after
/// a rebalance of the group, a lost connection, a crash or a shutdown a record can come again.
///
/// # Examples
///
/// ```
/// use oxbloom_messaging::kafka::{HandlerError, Listener};
///
/// let listener = Listener::new("Audit::on_event", "audit", |record| async move {
///     let text = std::str::from_utf8(record.body()).map_err(|_| HandlerError::Decode)?;
///     println!("an event of {} characters", text.chars().count());
///     Ok(())
/// })
/// .concurrency(4);
/// assert_eq!(listener.topic(), "audit");
/// ```
pub struct Listener {
    pub(crate) name: String,
    pub(crate) topic: String,
    pub(crate) concurrency: usize,
    pub(crate) handler: Handler,
}

impl Listener {
    /// A listener that calls `handler` for each record of `topic`. `name` identifies it in log
    /// events.
    ///
    /// The records of a partition run one after another, and the offset of a record is committed
    /// when it is done:
    ///
    /// - After `Ok`.
    /// - After an error or a panic the record runs again after `kafka.retry.delay`, up to
    ///   `kafka.retry.attempts` runs in total. Then it is copied to the dead-letter topic
    ///   `<topic>.dlq` and is done when the cluster has confirmed the copy.
    /// - After [`HandlerError::Decode`] it is copied at once. Return it for a record without a
    ///   body as well when the handler needs one; [`Record::body`] is then empty.
    ///
    /// Until then its partition waits; the other partitions go on. The copy has the same key,
    /// body and headers, and in addition the headers `x-oxbloom-original-topic`,
    /// `x-oxbloom-original-partition` and `x-oxbloom-original-offset`. It does not have the text
    /// of the error. A copy that fails, as when the dead-letter topic does not take the size, is
    /// repeated after pauses that grow from `kafka.retry.delay` to 30 seconds, or that stay at
    /// `kafka.retry.delay` when it is longer; the handler does not run again for it.
    ///
    /// A `topic` that ends in `.dlq` has no dead-letter topic. A record whose handler fails there
    /// runs again until it succeeds, after pauses that grow in the same way. One that does not
    /// decode is logged as an error and skipped; it stays stored in the topic.
    ///
    /// The runs are counted in memory. When the partition moves to another consumer or the
    /// application restarts, a record that is not done starts again with its first run. A copy
    /// can be there twice, after that or when its confirmation did not arrive in time.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::kafka::Listener;
    ///
    /// let listener = Listener::new("Orders::on_order", "orders", |_record| async { Ok(()) });
    /// assert_eq!(listener.topic(), "orders");
    /// ```
    pub fn new<F, Fut>(name: impl Into<String>, topic: impl Into<String>, handler: F) -> Self
    where
        F: Fn(Record) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), HandlerError>> + Send + 'static,
    {
        Self {
            name: name.into(),
            topic: topic.into(),
            concurrency: 1,
            handler: Arc::new(move |record| Box::pin(handler(record))),
        }
    }

    /// How many consumers of the group this listener has, 1 to 1024; a value outside is moved
    /// into that range. Default 1.
    ///
    /// Each consumer runs one handler at a time, so this is also the most handlers that run at
    /// once. Kafka gives each partition to one consumer: more of them than partitions stay
    /// idle. Each is an OS thread with connections of its own.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::kafka::Listener;
    ///
    /// let listener = Listener::new("Orders::on_order", "orders", |_| async { Ok(()) });
    /// assert!(format!("{:?}", listener.concurrency(4)).contains("concurrency: 4"));
    /// ```
    pub fn concurrency(mut self, concurrency: usize) -> Self {
        self.concurrency = concurrency.clamp(1, MAX_CONCURRENCY);
        self
    }

    /// The name of the topic.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::kafka::Listener;
    ///
    /// let listener = Listener::new("Orders::on_order", "orders", |_| async { Ok(()) });
    /// assert_eq!(listener.topic(), "orders");
    /// ```
    pub fn topic(&self) -> &str {
        &self.topic
    }
}

impl fmt::Debug for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Listener")
            .field("name", &self.name)
            .field("topic", &self.topic)
            .field("concurrency", &self.concurrency)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use rdkafka::message::{Header, OwnedHeaders};

    use super::*;

    #[test]
    fn a_header_is_the_last_of_its_name_and_only_text() {
        let headers = [
            ("tenant", Some(b"first".as_slice())),
            ("tenant", Some(b"last")),
            ("binary", Some(b"text")),
            ("binary", Some(b"\xff\xfe")),
            ("empty", None),
        ]
        .into_iter()
        .fold(OwnedHeaders::new(), |headers, (key, value)| {
            headers.insert(Header { key, value })
        });
        let (time, topic) = (Timestamp::CreateTime(7), "orders".to_owned());
        let record = Record::from_message(OwnedMessage::new(
            None,
            Some(b"k".to_vec()),
            topic,
            time,
            3,
            9,
            Some(headers),
        ));
        assert_eq!(record.header("tenant"), Some("last"));
        // Not the earlier value, which is a text.
        assert_eq!(record.header("binary"), None);
        assert_eq!(record.header("empty"), None);
        assert_eq!(record.header("Tenant"), None);
        assert_eq!(record.body(), b"");
        assert_eq!(record.key(), Some(b"k".as_slice()));
        assert_eq!((record.topic(), record.partition()), ("orders", 3));
        assert_eq!((record.offset(), record.timestamp()), (9, Some(7)));
    }
}
