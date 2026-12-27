//! The built-in failure analyzers, asked after the builder and bean analyzers.

use std::sync::Arc;

#[cfg(feature = "ai")]
mod ai;
#[cfg(feature = "amqp")]
mod amqp;
mod autoconfig;
mod beans;
#[cfg(feature = "cache")]
mod cache;
mod config;
#[cfg(any(
    feature = "data-postgres",
    feature = "data-mysql",
    feature = "data-sqlite"
))]
mod data;
#[cfg(feature = "http-client")]
mod http_client;
#[cfg(feature = "kafka")]
mod kafka;
#[cfg(feature = "logging")]
mod logging;
#[cfg(feature = "web")]
mod port;
#[cfg(feature = "redis")]
mod redis;
#[cfg(feature = "security")]
mod security;
#[cfg(feature = "ssl")]
mod ssl;

use crate::failure::FailureAnalyzer;

/// The built-in analyzers in match order.
pub(crate) fn builtin() -> Vec<Arc<dyn FailureAnalyzer>> {
    #[allow(unused_mut)]
    let mut analyzers: Vec<Arc<dyn FailureAnalyzer>> = vec![
        Arc::new(config::MissingConfigKeyAnalyzer),
        Arc::new(beans::BeanWiringAnalyzer),
        Arc::new(autoconfig::AutoConfigurationCycleAnalyzer),
    ];
    #[cfg(feature = "web")]
    analyzers.push(Arc::new(port::PortInUseAnalyzer));
    #[cfg(feature = "security")]
    analyzers.push(Arc::new(security::SecurityAnalyzer));
    #[cfg(feature = "security")]
    analyzers.push(Arc::new(security::SessionManagementAnalyzer));
    #[cfg(feature = "security")]
    analyzers.push(Arc::new(security::RememberMeAnalyzer));
    #[cfg(feature = "security")]
    analyzers.push(Arc::new(security::JwtConfigAnalyzer));
    #[cfg(feature = "oauth2")]
    analyzers.push(Arc::new(security::OAuth2Analyzer));
    #[cfg(feature = "logging")]
    analyzers.push(Arc::new(logging::LoggingConfigAnalyzer));
    #[cfg(feature = "ssl")]
    analyzers.push(Arc::new(ssl::SslAnalyzer));
    #[cfg(feature = "http-client")]
    analyzers.push(Arc::new(http_client::HttpClientConfigAnalyzer));
    #[cfg(any(
        feature = "data-postgres",
        feature = "data-mysql",
        feature = "data-sqlite"
    ))]
    {
        analyzers.push(Arc::new(data::DataConfigAnalyzer));
        analyzers.push(Arc::new(data::DataUnreachableAnalyzer));
        analyzers.push(Arc::new(data::DataMigrationAnalyzer));
    }
    #[cfg(feature = "redis")]
    {
        analyzers.push(Arc::new(redis::RedisConfigAnalyzer));
        analyzers.push(Arc::new(redis::RedisUnreachableAnalyzer));
    }
    #[cfg(feature = "cache")]
    analyzers.push(Arc::new(cache::CacheConfigAnalyzer));
    #[cfg(feature = "amqp")]
    {
        analyzers.push(Arc::new(amqp::AmqpConfigAnalyzer));
        analyzers.push(Arc::new(amqp::AmqpStartAnalyzer));
    }
    #[cfg(feature = "kafka")]
    {
        analyzers.push(Arc::new(kafka::KafkaConfigAnalyzer));
        analyzers.push(Arc::new(kafka::KafkaStartAnalyzer));
    }
    #[cfg(feature = "ai")]
    analyzers.push(Arc::new(ai::AiConfigAnalyzer));
    analyzers
}

/// The key name of an `unknown field `name`, ...` message, when it is a plain key name.
#[cfg(any(
    feature = "oauth2",
    feature = "redis",
    feature = "cache",
    feature = "amqp"
))]
fn unknown_field(message: &str) -> Option<&str> {
    let rest = message.strip_prefix("unknown field `")?;
    let name = &rest[..rest.find('`')?];
    let plain = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    plain.then_some(name)
}
