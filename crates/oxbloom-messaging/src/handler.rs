//! [`HandlerError`], which the handlers of the AMQP and the Kafka listeners return.

use std::fmt;

/// Why a handler did not process a message.
///
/// An AMQP message is then dead-lettered, or, on a queue whose name ends in `.dlq`, put back. A
/// job that [`Failed`](Self::Failed) runs again while it has attempts left. So does a Kafka
/// record, which then goes to the dead-letter topic.
///
/// # Examples
///
/// ```
/// # #[cfg(feature = "amqp")]
/// use oxbloom_messaging::amqp::HandlerError;
/// # #[cfg(not(feature = "amqp"))]
/// # use oxbloom_messaging::kafka::HandlerError;
///
/// let error = HandlerError::Failed("out of stock".to_owned());
/// assert_eq!(error.to_string(), "out of stock");
/// assert_eq!(HandlerError::Decode.to_string(), "the message could not be decoded");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HandlerError {
    /// The body is not what the handler expects. It carries no detail, because a decoder's
    /// error can quote the body. A job or a Kafka record is not tried again after it.
    Decode,
    /// The handler failed. The text is logged with the name of the listener, so it must not
    /// contain a secret or the message.
    Failed(String),
}

impl fmt::Display for HandlerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode => f.write_str("the message could not be decoded"),
            Self::Failed(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for HandlerError {}
