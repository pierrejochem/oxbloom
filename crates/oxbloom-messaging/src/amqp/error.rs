//! [`AmqpError`], the error of the AMQP module.

use std::fmt;

/// The failure of an AMQP operation.
///
/// Every variant has a fixed message and no payload, so an error can be logged and shown
/// without leaking the URL, a host name, a password, a message or a text of the broker.
///
/// # Examples
///
/// ```
/// use oxbloom_messaging::amqp::AmqpError;
///
/// assert_eq!(AmqpError::Connect.to_string(), "could not connect to the AMQP broker");
/// let boxed: Box<dyn std::error::Error> = Box::new(AmqpError::Unroutable);
/// assert_eq!(boxed.to_string(), "no queue receives the message");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AmqpError {
    /// The URL is not a usable `amqp://` or `amqps://` URL.
    InvalidUrl,
    /// The TLS material of the SSL bundle is missing or unusable.
    Tls,
    /// An SSL bundle is set and the URL is not `amqps://`.
    BundleWithoutTls,
    /// The broker could not be reached, or it refused the TLS or AMQP handshake.
    Connect,
    /// The broker did not answer within the time limit. A publish may still have reached it.
    Timeout,
    /// A message could not be written as JSON.
    Serialize,
    /// No queue receives the message.
    Unroutable,
    /// The broker refused to take the message.
    Rejected,
    /// The message could not be published.
    Publish,
    /// A queue, exchange or binding could not be declared.
    Declaration,
    /// A queue could not be subscribed to.
    Subscribe,
    /// Two listeners are on the same queue.
    DuplicateQueue,
}

impl fmt::Display for AmqpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidUrl => "the AMQP URL is invalid; use `amqp://` or `amqps://`",
            Self::Tls => "the TLS configuration of AMQP is unusable",
            Self::BundleWithoutTls => "an SSL bundle for AMQP needs an `amqps://` URL",
            Self::Connect => "could not connect to the AMQP broker",
            Self::Timeout => {
                "the AMQP broker did not answer in time; a published message may still have \
                 reached it"
            }
            Self::Serialize => "the message could not be written as JSON",
            Self::Unroutable => "no queue receives the message",
            Self::Rejected => "the AMQP broker refused the message",
            Self::Publish => "the message could not be published",
            Self::Declaration => "a queue, exchange or binding could not be declared",
            Self::Subscribe => "a queue could not be subscribed to",
            Self::DuplicateQueue => "two AMQP listeners are on the same queue",
        })
    }
}

impl std::error::Error for AmqpError {}
