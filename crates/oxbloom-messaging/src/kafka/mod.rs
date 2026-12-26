//! Kafka on `rdkafka`, the client over `librdkafka` (ADR 0106).
//!
//! [`KafkaSettings`] reads the `kafka.*` keys, [`check_connection`] connects with them and
//! [`KafkaTemplate`] publishes. The listeners are not implemented yet. TLS (`kafka.tls`) is the vendored
//! OpenSSL: it trusts the system root certificates, or, with the feature `ssl`, the trust
//! store of an `oxbloom-ssl` bundle given as [`TlsMaterial`]. No error, no `Debug` output
//! and no log line of this module contains the SASL password or a private key.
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
mod error;
mod settings;
mod template;

pub use client::{TlsMaterial, check_connection, check_settings};
pub use error::KafkaError;
pub use settings::{KafkaSettings, PROPERTIES, SaslMechanism, SaslSettings};
pub use template::KafkaTemplate;
