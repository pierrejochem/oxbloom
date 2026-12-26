//! [`Listener`], what its handler receives ([`Delivery`]) and returns ([`HandlerError`]), and
//! [`AmqpListeners`], the source of an application's listeners.

use std::fmt;
use std::pin::Pin;
use std::sync::Arc;

use lapin::types::{AMQPValue, FieldTable, ShortString};

use crate::jobs::retry::attempt_of;
use crate::jobs::{Job, JobContext};
use crate::macro_support::decode;

type HandlerFuture = Pin<Box<dyn Future<Output = Result<(), HandlerError>> + Send>>;

/// The function that a listener calls for each message.
pub(crate) type Handler = Arc<dyn Fn(Delivery) -> HandlerFuture + Send + Sync>;

/// A component that has AMQP listeners.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_messaging::amqp::{AmqpListeners, Listener};
///
/// struct Orders;
///
/// impl AmqpListeners for Orders {
///     fn amqp_listeners(self: Arc<Self>) -> Vec<Listener> {
///         vec![Listener::new("Orders::on_order", "orders", move |delivery| {
///             let orders = self.clone();
///             async move { orders.on_order(delivery.body()).await }
///         })]
///     }
/// }
///
/// impl Orders {
///     async fn on_order(&self, body: &[u8]) -> Result<(), oxbloom_messaging::amqp::HandlerError> {
///         println!("an order of {} bytes", body.len());
///         Ok(())
///     }
/// }
///
/// assert_eq!(Arc::new(Orders).amqp_listeners()[0].queue(), "orders");
/// ```
pub trait AmqpListeners: Send + Sync + 'static {
    /// The listeners of this component.
    fn amqp_listeners(self: Arc<Self>) -> Vec<Listener>;
}

/// Why a handler did not process a message. The message is then dead-lettered, or, on a queue
/// whose name ends in `.dlq`, put back. A job that [`Failed`](Self::Failed) runs again while it
/// has attempts left.
///
/// # Examples
///
/// ```
/// use oxbloom_messaging::amqp::HandlerError;
///
/// let error = HandlerError::Failed("out of stock".to_owned());
/// assert_eq!(error.to_string(), "out of stock");
/// assert_eq!(HandlerError::Decode.to_string(), "the message could not be decoded");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HandlerError {
    /// The body is not what the handler expects. It carries no detail, because a decoder's
    /// error can quote the body. A job is not tried again after it.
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

/// A message as a handler receives it. A clone shares the content.
///
/// The `Debug` output contains neither the body nor the headers.
///
/// # Examples
///
/// ```
/// use oxbloom_messaging::amqp::Delivery;
///
/// // For the test of a handler; the other parts are empty.
/// let delivery = Delivery::new(br#"{"id":7}"#.to_vec());
/// assert_eq!(delivery.body(), br#"{"id":7}"#);
/// assert_eq!(delivery.routing_key(), "");
/// assert!(!format!("{delivery:?}").contains("id"));
/// ```
#[derive(Clone)]
pub struct Delivery(Arc<Content>);

struct Content {
    body: Vec<u8>,
    exchange: ShortString,
    routing_key: ShortString,
    redelivered: bool,
    headers: FieldTable,
}

impl Delivery {
    /// A message with this body and no exchange, routing key or headers, for tests.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::amqp::Delivery;
    ///
    /// assert_eq!(Delivery::new(b"42".to_vec()).body(), b"42");
    /// ```
    pub fn new(body: Vec<u8>) -> Self {
        Self(Arc::new(Content {
            body,
            exchange: ShortString::default(),
            routing_key: ShortString::default(),
            redelivered: false,
            headers: FieldTable::default(),
        }))
    }

    pub(crate) fn from_broker(delivery: lapin::message::Delivery) -> Self {
        Self(Arc::new(Content {
            body: delivery.data,
            exchange: delivery.exchange,
            routing_key: delivery.routing_key,
            redelivered: delivery.redelivered,
            headers: delivery.properties.headers().clone().unwrap_or_default(),
        }))
    }

    /// The bytes of the message.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::amqp::Delivery;
    ///
    /// assert_eq!(Delivery::new(b"42".to_vec()).body().len(), 2);
    /// ```
    pub fn body(&self) -> &[u8] {
        &self.0.body
    }

    /// The routing key it was published with; the queue name for the default exchange. On a
    /// dead-letter queue this is the name of that queue.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::amqp::{Delivery, HandlerError};
    ///
    /// async fn on_event(delivery: Delivery) -> Result<(), HandlerError> {
    ///     if delivery.routing_key() == "order.placed" {
    ///         println!("a new order");
    ///     }
    ///     Ok(())
    /// }
    /// # drop(on_event(Delivery::new(Vec::new())));
    /// ```
    pub fn routing_key(&self) -> &str {
        self.0.routing_key.as_str()
    }

    /// The exchange it was published to; empty for the default exchange.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::amqp::Delivery;
    ///
    /// assert_eq!(Delivery::new(Vec::new()).exchange(), "");
    /// ```
    pub fn exchange(&self) -> &str {
        self.0.exchange.as_str()
    }

    pub(crate) fn headers(&self) -> &FieldTable {
        &self.0.headers
    }

    /// Whether the broker has delivered the message before, so it may have been processed.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::amqp::Delivery;
    ///
    /// assert!(!Delivery::new(Vec::new()).redelivered());
    /// ```
    pub fn redelivered(&self) -> bool {
        self.0.redelivered
    }

    /// The header `name`, or `None` when it is missing or not a UTF-8 text. The name is
    /// case-sensitive.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::amqp::Delivery;
    ///
    /// assert_eq!(Delivery::new(Vec::new()).header("tenant"), None);
    /// ```
    pub fn header(&self, name: &str) -> Option<&str> {
        match self.0.headers.inner().get(name)? {
            AMQPValue::LongString(text) => std::str::from_utf8(text.as_bytes()).ok(),
            AMQPValue::ShortString(text) => Some(text.as_str()),
            _ => None,
        }
    }
}

impl fmt::Debug for Delivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Delivery")
            .field("exchange", &self.exchange())
            .field("routing_key", &self.routing_key())
            .field("redelivered", &self.redelivered())
            .finish_non_exhaustive()
    }
}

/// A queue and the function that handles its messages.
///
/// A [`ListenerContainer`](super::ListenerContainer) runs it. Delivery is at least once: after
/// a lost connection, a crash or a shutdown a message can come again.
///
/// # Examples
///
/// ```
/// use oxbloom_messaging::amqp::{HandlerError, Listener};
///
/// let listener = Listener::new("Audit::on_event", "audit", |delivery| async move {
///     let text = std::str::from_utf8(delivery.body()).map_err(|_| HandlerError::Decode)?;
///     println!("an event of {} characters", text.chars().count());
///     Ok(())
/// })
/// .concurrency(4)
/// .binding("events", "order.*");
/// assert_eq!(listener.queue(), "audit");
/// ```
pub struct Listener {
    pub(crate) name: String,
    pub(crate) queue: String,
    pub(crate) concurrency: usize,
    /// The exchange and the routing key.
    pub(crate) binding: Option<(String, String)>,
    pub(crate) handler: Handler,
    /// The most runs of a job, at least 1; `None` for a listener that is not for jobs.
    pub(crate) retry: Option<u32>,
}

impl Listener {
    /// A listener that calls `handler` for each message of `queue`. `name` identifies it in
    /// log events.
    ///
    /// `Ok` acknowledges the message. An error or a panic dead-letters it.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::amqp::Listener;
    ///
    /// let listener = Listener::new("Orders::on_order", "orders", |_delivery| async { Ok(()) });
    /// assert_eq!(listener.queue(), "orders");
    /// ```
    pub fn new<F, Fut>(name: impl Into<String>, queue: impl Into<String>, handler: F) -> Self
    where
        F: Fn(Delivery) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), HandlerError>> + Send + 'static,
    {
        Self {
            name: name.into(),
            queue: queue.into(),
            concurrency: 1,
            binding: None,
            handler: Arc::new(move |delivery| Box::pin(handler(delivery))),
            retry: None,
        }
    }

    /// A listener that calls `handler` for each job on the queue of `J`. `name` identifies it
    /// in log events.
    ///
    /// `Ok` acknowledges the job. After an error or a panic it waits in the broker for the
    /// next of `amqp.jobs.retry-delays` and runs again, up to [`Job::attempts`] runs in all, of
    /// which 0 counts as 1. After the last one, and at once when the body is not a `J` or the
    /// handler returns [`HandlerError::Decode`], it is dead-lettered.
    ///
    /// A job can run more often than that, with the same attempt number: after a lost
    /// connection, a crash or a shutdown it comes again. The handler must tolerate a repeat.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::amqp::Listener;
    /// use oxbloom_messaging::jobs::{Job, JobContext};
    /// use serde::{Deserialize, Serialize};
    ///
    /// #[derive(Serialize, Deserialize, Job)]
    /// #[job(queue = "mail", attempts = 3)]
    /// struct SendWelcomeMail {
    ///     user_id: u64,
    /// }
    ///
    /// let listener = Listener::job(
    ///     "Mailer::send",
    ///     |job: SendWelcomeMail, context: JobContext| async move {
    ///         println!("mail to {}, run {}", job.user_id, context.attempt());
    ///         Ok(())
    ///     },
    /// );
    /// assert_eq!(listener.queue(), "mail");
    /// ```
    pub fn job<J, F, Fut>(name: impl Into<String>, handler: F) -> Self
    where
        J: Job,
        F: Fn(J, JobContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), HandlerError>> + Send + 'static,
    {
        let attempts = J::attempts().max(1);
        let run = move |delivery: Delivery| {
            let context = JobContext::new(attempt_of(delivery.headers()), attempts);
            let run = decode(&delivery).map(|job| handler(job, context));
            async move { run?.await }
        };
        Self {
            retry: Some(attempts),
            ..Self::new(name, J::queue(), run)
        }
    }

    /// How many messages are handled at once, 1 to 65535; a value outside is moved into that
    /// range. Default 1, which keeps the order of the queue as long as no message comes again.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::amqp::Listener;
    ///
    /// let listener = Listener::new("Orders::on_order", "orders", |_| async { Ok(()) });
    /// assert!(format!("{:?}", listener.concurrency(4)).contains("concurrency: 4"));
    /// ```
    pub fn concurrency(mut self, concurrency: usize) -> Self {
        self.concurrency = concurrency.clamp(1, usize::from(u16::MAX));
        self
    }

    /// Also receives what is published to the topic exchange `exchange` with a routing key that
    /// matches `routing_key`, in which `*` stands for one word and `#` for any number.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::amqp::Listener;
    ///
    /// let listener = Listener::new("Audit::on_event", "audit", |_| async { Ok(()) })
    ///     .binding("events", "order.*");
    /// assert_eq!(listener.queue(), "audit");
    /// ```
    pub fn binding(mut self, exchange: impl Into<String>, routing_key: impl Into<String>) -> Self {
        self.binding = Some((exchange.into(), routing_key.into()));
        self
    }

    /// The name of the queue.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_messaging::amqp::Listener;
    ///
    /// let listener = Listener::new("Orders::on_order", "orders", |_| async { Ok(()) });
    /// assert_eq!(listener.queue(), "orders");
    /// ```
    pub fn queue(&self) -> &str {
        &self.queue
    }
}

impl fmt::Debug for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Listener")
            .field("name", &self.name)
            .field("queue", &self.queue)
            .field("concurrency", &self.concurrency)
            .field("binding", &self.binding)
            .finish_non_exhaustive()
    }
}
