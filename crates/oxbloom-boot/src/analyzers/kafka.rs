//! The Kafka analyzers: an invalid `kafka` key, a bean that cannot be built, and a failure to
//! reach the cluster or to find or create a topic at start.

use oxbloom_config::ConfigError;
use oxbloom_messaging::kafka::KafkaError;

use crate::autoconfigure::{KafkaBuildError, KafkaStartError};
use crate::error::StartupError;
use crate::failure::{FailureAnalysis, FailureAnalyzer};

/// Recognises a `ConfigError::Invalid` for a key under `kafka` anywhere in the cause chain, and
/// a TLS configuration or listener container that could not be built. The report names the key
/// with a fixed text and leaves out the configuration error's message, so no value can reach it,
/// except for the messages of `kafka.ssl-bundle`, which are fixed texts that list bundle names
/// at most.
pub(crate) struct KafkaConfigAnalyzer;

impl FailureAnalyzer for KafkaConfigAnalyzer {
    fn analyze(&self, failure: &StartupError) -> Option<FailureAnalysis> {
        if let Some(build) = failure.find_cause::<KafkaBuildError>() {
            return Some(build_failure(build.0));
        }
        let ConfigError::Invalid { key, message, .. } = failure.find_cause::<ConfigError>()? else {
            return None;
        };
        if key != "kafka" && !key.starts_with("kafka.") {
            return None;
        }
        if key == "kafka.ssl-bundle" {
            return Some(FailureAnalysis::new(
                format!("The Kafka key `{key}` is not usable ({message})."),
                "Set it to the name of a bundle defined under `ssl.bundle.pem.<name>` or \
                 `ssl.bundle.pkcs12.<name>` (this needs the `ssl` feature) and set `kafka.tls`, \
                 or remove it.",
            ));
        }
        // `KafkaSettings` names an unknown key in full and gives this message.
        let description = if message == "unknown key" {
            format!("The Kafka configuration key `{key}` is unknown.")
        } else {
            format!("The Kafka configuration key `{key}` is not valid.")
        };
        Some(FailureAnalysis::new(
            description,
            "Fix the `kafka` section: `bootstrap-servers` is required as `host:port`, comma \
             separated; `connect-timeout`, `publish-timeout` and `shutdown-timeout` are \
             durations such as `5s` above zero; `retry.attempts` is at least 1; `tls`, \
             `connect-on-startup` and `declare` are `true` or `false`; `sasl` needs \
             `mechanism`, `username` and `password`.",
        ))
    }
}

/// The report of a bean that could not be built, by the kind of error.
fn build_failure(error: KafkaError) -> FailureAnalysis {
    let action = match error {
        KafkaError::BundleWithoutTls => "Set `kafka.tls = true`, or remove `kafka.ssl-bundle`.",
        KafkaError::Tls => {
            "Check the bundle that `kafka.ssl-bundle` names: it needs a usable trust store or \
             client certificate."
        }
        KafkaError::NoGroup => "Set `kafka.group-id`: the consumer group of the listeners.",
        KafkaError::DuplicateTopic => {
            "Give every `#[kafka_listener]` a topic of its own: two listeners are on the same \
             topic."
        }
        _ => {
            "Check the topics of the `#[kafka_listener]` attributes: ASCII letters, digits, \
             `.`, `_` and `-`, at most 249 characters with the `.dlq` of the dead-letter topic."
        }
    };
    FailureAnalysis::new(format!("Kafka cannot be set up: {error}."), action)
}

/// Recognises a failure of the check, the topics or the consumers at start. The report names
/// the key to change and never shows a secret.
pub(crate) struct KafkaStartAnalyzer;

impl FailureAnalyzer for KafkaStartAnalyzer {
    fn analyze(&self, failure: &StartupError) -> Option<FailureAnalysis> {
        const UNREACHABLE: &str = "Check `kafka.bootstrap-servers`, the network path to the \
             brokers, `kafka.tls` and the credentials under `kafka.sasl`. Set \
             `kafka.connect-on-startup = false` to start without the cluster.";
        let (description, action) = match failure.find_cause::<KafkaStartError>()?.0 {
            KafkaError::Connect | KafkaError::Timeout => (
                "The Kafka cluster is not reachable: it did not answer during the start \
                 (`kafka.connect-timeout`), or it refused the connection.",
                UNREACHABLE,
            ),
            KafkaError::Tls | KafkaError::BundleWithoutTls => (
                "The TLS configuration of Kafka is unusable.",
                "Set `kafka.tls = true` with `kafka.ssl-bundle` and check the bundle, or remove \
                 `kafka.ssl-bundle`.",
            ),
            KafkaError::Topic => (
                "A Kafka topic could not be looked up or created: it may be missing, or the \
                 user may lack the permission.",
                "With `kafka.declare` set to `false`, create the topic of every listener and \
                 its `<topic>.dlq`; with `true`, give the user the permission to create them.",
            ),
            KafkaError::Subscribe => (
                "A Kafka consumer could not be started: the system gave no thread.",
                "Lower the `concurrency` of the `#[kafka_listener]` attributes, or raise the \
                 thread limit of the process.",
            ),
            _ => return None,
        };
        Some(FailureAnalysis::new(description, action))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ServiceError, StartupPhase};
    use oxbloom_di::DiError;
    use oxbloom_messaging::kafka::ListenerContainer;

    fn analyze(
        analyzer: &dyn FailureAnalyzer,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Option<FailureAnalysis> {
        analyzer.analyze(&StartupError::new(StartupPhase::Container, source))
    }

    #[test]
    fn an_invalid_kafka_key_is_named_and_the_message_is_not() {
        let di: DiError = ConfigError::invalid("kafka.sasl.password", "hunter2").into();
        let a = analyze(&KafkaConfigAnalyzer, di).unwrap();
        assert_eq!(
            a.description(),
            "The Kafka configuration key `kafka.sasl.password` is not valid."
        );
        assert!(!a.to_string().contains("hunter2"));
    }

    #[test]
    fn every_build_error_says_what_to_change() {
        for (error, part) in [
            (KafkaError::Tls, "`kafka.ssl-bundle`"),
            (KafkaError::BundleWithoutTls, "`kafka.tls = true`"),
            (KafkaError::NoGroup, "`kafka.group-id`"),
            (KafkaError::DuplicateTopic, "topic of its own"),
            (KafkaError::InvalidTopic, "249 characters"),
        ] {
            let di = DiError::creation_from::<ListenerContainer>(KafkaBuildError(error));
            let a = analyze(&KafkaConfigAnalyzer, di).unwrap();
            assert!(a.action().unwrap().contains(part), "{a}");
        }
    }

    #[test]
    fn every_start_error_names_what_to_change() {
        for (error, key) in [
            (KafkaError::Connect, "`kafka.bootstrap-servers`"),
            (KafkaError::Timeout, "`kafka.bootstrap-servers`"),
            (KafkaError::Tls, "`kafka.ssl-bundle`"),
            (KafkaError::BundleWithoutTls, "`kafka.ssl-bundle`"),
            (KafkaError::Topic, "`kafka.declare`"),
            (KafkaError::Subscribe, "`concurrency`"),
        ] {
            let error = ServiceError::new(KafkaStartError(error));
            let a = analyze(&KafkaStartAnalyzer, error).unwrap();
            assert!(a.action().unwrap().contains(key), "{a}");
        }
    }

    #[test]
    fn other_keys_and_errors_are_none() {
        let other = ConfigError::invalid("kafka-cluster.url", "x");
        assert!(analyze(&KafkaConfigAnalyzer, other).is_none());
        // An error of the application's own publishing is not a failed start.
        assert!(analyze(&KafkaStartAnalyzer, KafkaError::Connect).is_none());
        assert!(analyze(&KafkaConfigAnalyzer, KafkaError::Connect).is_none());
    }
}
