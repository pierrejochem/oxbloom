//! AMQP 0-9-1 (RabbitMQ) on `lapin`.
//!
//! [`AmqpSettings`] reads the `amqp.*` keys, [`check_connection`] connects with them,
//! [`RabbitTemplate`] publishes and [`ListenerContainer`] runs [`Listener`]s. TLS
//! (`amqps://`) is rustls with `aws-lc-rs`, never `ring` or OpenSSL; it trusts the platform
//! root certificates, or, with the feature `ssl`, the trust store of an `oxbloom-ssl` bundle
//! given as [`TlsMaterial`]. No error and no `Debug` output contains the URL.
//!
//! # Examples
//!
//! ```no_run
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use oxbloom_config::Config;
//! use oxbloom_messaging::amqp::{AmqpSettings, TlsMaterial, check_connection};
//!
//! let config = Config::from_str("[amqp]\nurl = \"amqp://localhost\"")?;
//! check_connection(&AmqpSettings::from_config(&config)?, &TlsMaterial::default()).await?;
//! # Ok(())
//! # }
//! ```

pub(crate) mod connection;
mod container;
pub(crate) mod declare;
mod error;
mod listener;
mod meters;
mod settings;
mod template;

pub use connection::{TlsMaterial, check_connection, check_settings};
pub use container::ListenerContainer;
pub use error::AmqpError;
pub use listener::{AmqpListeners, Delivery, HandlerError, Listener};
pub use settings::{AmqpSettings, PROPERTIES};
pub use template::RabbitTemplate;
