//! Production-ready endpoints for Oxbloom: health, availability and application info.
//!
//! [`Availability`] holds the liveness and readiness states, and a [`HealthIndicator`]
//! reports the [`Health`] of one dependency. [`Status::worst`] combines several statuses
//! into one.
//!
//! # Examples
//!
//! ```
//! use oxbloom_actuator::{Availability, Readiness, Status};
//!
//! let availability = Availability::new();
//! availability.set_readiness(Readiness::AcceptingTraffic);
//! assert_eq!(availability.readiness(), Readiness::AcceptingTraffic);
//! assert_eq!(Status::worst([Status::Up, Status::Down]), Status::Down);
//! ```

mod availability;
pub mod build;
mod health;
mod info;
mod settings;

#[cfg(feature = "web")]
mod controller;
#[cfg(feature = "data")]
mod data_indicator;
#[cfg(feature = "kafka")]
mod kafka_indicator;
#[cfg(feature = "logging")]
mod loggers;
#[cfg(feature = "metrics")]
mod metrics;
#[cfg(feature = "amqp")]
mod rabbit_indicator;
#[cfg(feature = "redis")]
mod redis_indicator;
#[cfg(feature = "ssl")]
mod ssl_indicator;

pub use availability::{Availability, Liveness, Readiness};
pub use health::{Health, HealthIndicator, HealthRunner, Status};
pub use info::{BuildInfo, Info, InfoContributor, Platform};
pub use settings::ActuatorSettings;

#[cfg(feature = "web")]
pub use controller::ActuatorController;

#[cfg(feature = "data")]
pub use data_indicator::DataHealthIndicator;
#[cfg(feature = "kafka")]
pub use kafka_indicator::KafkaHealthIndicator;
#[cfg(feature = "amqp")]
pub use rabbit_indicator::RabbitHealthIndicator;
#[cfg(feature = "redis")]
pub use redis_indicator::RedisHealthIndicator;
#[cfg(feature = "ssl")]
pub use ssl_indicator::SslHealthIndicator;
