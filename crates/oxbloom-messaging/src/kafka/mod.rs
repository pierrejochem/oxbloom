//! Kafka on `rdkafka`, the client over `librdkafka` (ADR 0106).
//!
//! [`KafkaSettings`] reads the `kafka.*` keys, [`check_connection`] connects with them,
//! [`KafkaTemplate`] publishes and a [`ListenerContainer`] runs [`Listener`]s. A record whose
//! handler fails runs again and then goes to the dead-letter topic `<topic>.dlq`; see
//! [`Listener::new`]. TLS (`kafka.tls`) is the vendored OpenSSL: it trusts the system root
//! certificates, or, with the feature `ssl`, the trust store of an `oxbloom-ssl` bundle given as
//! [`TlsMaterial`]. No error, no `Debug` output and no log line of this module contains the SASL
//! password or a private key.
//!
//! # Examples
//!
//! ```no_run
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use oxbloom_config::Config;
//! use oxbloom_messaging::kafka::{KafkaSettings, TlsMaterial, check_connection};
//!
//! let config = Config::from_str("[kafka]\nbootstrap-servers = \"localhost:9092\"")?;
//! check_connection(&KafkaSettings::from_config(&config)?, &TlsMaterial::default()).await?;
//! # Ok(())
//! # }
//! ```

mod client;
mod consumer;
mod container;
mod error;
mod listener;
mod settings;
mod template;
mod topics;

pub use client::{TlsMaterial, check_connection, check_settings};
pub use container::ListenerContainer;
pub use error::KafkaError;
pub use listener::{HandlerError, KafkaListeners, Listener, Record};
pub use settings::{KafkaSettings, PROPERTIES, SaslMechanism, SaslSettings};
pub use template::KafkaTemplate;
