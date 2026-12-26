//! [`KafkaError`], the error of the Kafka module.

use std::fmt;

/// The failure of a Kafka operation.
///
/// Every variant has a fixed message and no payload, so an error can be logged and shown
/// without leaking a host name, a password, a key, a record or a text of the client library.
///
/// # Examples
///
/// ```
/// use oxbloom_messaging::kafka::KafkaError;
///
/// assert_eq!(KafkaError::Connect.to_string(), "could not connect to the Kafka cluster");
/// let boxed: Box<dyn std::error::Error> = Box::new(KafkaError::UnknownTopic);
/// assert_eq!(boxed.to_string(), "the Kafka topic does not exist");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum KafkaError {
    /// The TLS material of the SSL bundle is missing or unusable.
    Tls,
    /// An SSL bundle is set and `kafka.tls` is not.
    BundleWithoutTls,
    /// The cluster could not be reached, or it refused the TLS or SASL handshake. From a
    /// publish, the record may still have reached the cluster.
    Connect,
    /// No confirmation arrived within the time limit. A published record may still have
    /// reached the cluster.
    Timeout,
    /// A record could not be written as JSON.
    Serialize,
    /// The topic does not exist.
    UnknownTopic,
    /// The record is larger than the client or the cluster takes.
    TooLarge,
    /// The record could not be published.
    Publish,
    /// A topic could not be looked up or created.
    Topic,
    /// A topic could not be subscribed to.
    Subscribe,
    /// Two listeners are on the same topic.
    DuplicateTopic,
    /// There are listeners and no `kafka.group-id`.
    NoGroup,
    /// A topic name is not legal, or too long for its dead-letter topic.
    InvalidTopic,
}

impl fmt::Display for KafkaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Tls => "the TLS configuration of Kafka is unusable",
            Self::BundleWithoutTls => "an SSL bundle for Kafka needs `kafka.tls`",
            Self::Connect => "could not connect to the Kafka cluster",
            Self::Timeout => {
                "the Kafka cluster did not confirm in time; a published record may still have \
                 reached it"
            }
            Self::Serialize => "the record could not be written as JSON",
            Self::UnknownTopic => "the Kafka topic does not exist",
            Self::TooLarge => "the record is too large for Kafka",
            Self::Publish => "the record could not be published",
            Self::Topic => "a Kafka topic could not be looked up or created",
            Self::Subscribe => "a Kafka topic could not be subscribed to",
            Self::DuplicateTopic => "two Kafka listeners are on the same topic",
            Self::NoGroup => "Kafka listeners need `kafka.group-id`",
            Self::InvalidTopic => "a Kafka topic name is not legal",
        })
    }
}

impl std::error::Error for KafkaError {}
