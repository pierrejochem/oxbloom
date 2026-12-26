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
//! `rdkafka`. It is independent of `amqp`, and it is the only feature that brings OpenSSL.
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

#[cfg(feature = "amqp")]
mod macro_support;

#[cfg(feature = "amqp")]
pub use oxbloom_macros::{amqp_listener, amqp_listeners, job_handler, job_handlers};

/// What the attributes of this crate expand to, and its tests use. Not a public API.
#[cfg(feature = "amqp")]
#[doc(hidden)]
pub mod __private {
    pub use crate::macro_support::{IntoHandlerResult, call, decode};
}
