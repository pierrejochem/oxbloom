//! Messaging for Oxbloom.
//!
//! The cargo feature `amqp` (off by default) adds the module `amqp`: the connection to a
//! RabbitMQ broker over AMQP 0-9-1. The feature `ssl` adds the trust roots and client identity
//! of an `oxbloom-ssl` bundle. Without a feature the crate is empty and has no dependencies.

#[cfg(feature = "amqp")]
pub mod amqp;
