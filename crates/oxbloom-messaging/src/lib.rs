//! Messaging for Oxbloom.
//!
//! The cargo feature `amqp` (off by default) adds the module `amqp`: the connection to a
//! RabbitMQ broker over AMQP 0-9-1, and the attributes `#[amqp_listeners]` and
//! `#[amqp_listener]`, which make listeners of methods. It also adds the module `jobs`: typed
//! background jobs, run by the methods that `#[job_handlers]` and `#[job_handler]` mark. The
//! feature `ssl` adds the trust roots and client identity
//! of an `oxbloom-ssl` bundle to the clients that are turned on.
//!
//! The cargo feature `kafka` (off by default) adds the module `kafka`, the Kafka side on
//! `rdkafka`, and the attributes `#[kafka_listeners]` and `#[kafka_listener]`. It is independent
//! of `amqp`, and it is the only feature that brings OpenSSL.
//!
//! Without a feature the crate is empty and has no dependencies.

#[cfg(feature = "amqp")]
pub mod amqp;

#[cfg(feature = "amqp")]
pub mod jobs;

#[cfg(feature = "kafka")]
pub mod kafka;

#[cfg(any(feature = "amqp", feature = "kafka"))]
mod handler;

#[cfg(any(feature = "amqp", feature = "kafka"))]
mod macro_support;

#[cfg(feature = "amqp")]
pub use oxbloom_macros::{amqp_listener, amqp_listeners, job_handler, job_handlers};

// The examples are here: they need the feature `kafka`, which the tests of `oxbloom-macros`
// must not turn on.
/// Marks an `impl` block whose methods consume Kafka topics.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_messaging::kafka::{KafkaListeners, Record};
/// use oxbloom_messaging::kafka_listeners;
///
/// #[derive(serde::Deserialize)]
/// struct Order {
///     id: u32,
/// }
///
/// struct Orders;
///
/// #[kafka_listeners]
/// impl Orders {
///     #[kafka_listener(topic = "orders", concurrency = 3)]
///     async fn on_order(&self, order: Order) -> Result<(), std::io::Error> {
///         println!("order {}", order.id);
///         Ok(())
///     }
///
///     #[kafka_listener(topic = "audit")]
///     async fn audit(&self, order: Order, record: Record) -> Result<(), std::io::Error> {
///         println!("offset {} for order {}", record.offset(), order.id);
///         Ok(())
///     }
/// }
///
/// let listeners = Arc::new(Orders).kafka_listeners();
/// assert_eq!(listeners[0].topic(), "orders");
/// assert_eq!(listeners[1].topic(), "audit");
/// ```
#[cfg(feature = "kafka")]
pub use oxbloom_macros::kafka_listeners;

/// Marks a method of a [`kafka_listeners`] block as the listener of a topic.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_messaging::kafka::KafkaListeners;
/// use oxbloom_messaging::kafka_listeners;
///
/// struct Audit;
///
/// #[kafka_listeners]
/// impl Audit {
///     #[kafka_listener(topic = "audit")]
///     async fn record(&self, event: String) -> Result<(), std::io::Error> {
///         println!("{event}");
///         Ok(())
///     }
/// }
///
/// assert_eq!(Arc::new(Audit).kafka_listeners()[0].topic(), "audit");
/// ```
#[cfg(feature = "kafka")]
pub use oxbloom_macros::kafka_listener;

/// What the attributes of this crate expand to, and its tests use. Not a public API.
#[cfg(any(feature = "amqp", feature = "kafka"))]
#[doc(hidden)]
pub mod __private {
    pub use crate::macro_support::IntoHandlerResult;
    #[cfg(feature = "amqp")]
    pub use crate::macro_support::{call, decode};
    #[cfg(feature = "kafka")]
    pub use crate::macro_support::{call_record, decode_record};
}
