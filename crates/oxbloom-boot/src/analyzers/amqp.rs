//! The AMQP analyzers: an invalid `amqp` key, a bean that cannot be built, and a failure to
//! reach the broker, to declare or to subscribe at start.

use oxbloom_config::ConfigError;
use oxbloom_messaging::amqp::AmqpError;

use crate::autoconfigure::{AmqpBuildError, AmqpStartError};
use crate::error::StartupError;
use crate::failure::{FailureAnalysis, FailureAnalyzer};

/// Recognises a `ConfigError::Invalid` for a key under `amqp` anywhere in the cause chain, and a
/// TLS configuration or listener container that could not be built. The report names the key
/// with a fixed text and leaves out the configuration error's message, so no value can reach it,
/// except for the name of an unknown key and the messages of `amqp.ssl-bundle`, which are fixed
/// texts that list bundle names at most.
pub(crate) struct AmqpConfigAnalyzer;

impl FailureAnalyzer for AmqpConfigAnalyzer {
    fn analyze(&self, failure: &StartupError) -> Option<FailureAnalysis> {
        if let Some(build) = failure.find_cause::<AmqpBuildError>() {
            return Some(build_failure(build.0));
        }
        let ConfigError::Invalid { key, message, .. } = failure.find_cause::<ConfigError>()? else {
            return None;
        };
        if key != "amqp" && !key.starts_with("amqp.") {
            return None;
        }
        if key == "amqp.ssl-bundle" {
            return Some(FailureAnalysis::new(
                format!("The AMQP key `{key}` is not usable ({message})."),
                "Set it to the name of a bundle defined under `ssl.bundle.pem.<name>` or \
                 `ssl.bundle.pkcs12.<name>` (this needs the `ssl` feature), or remove it.",
            ));
        }
        let description = match super::unknown_field(message) {
            Some(field) => format!("The AMQP configuration key `{key}.{field}` is unknown."),
            None => format!("The AMQP configuration key `{key}` is not valid."),
        };
        Some(FailureAnalysis::new(
            description,
            "Fix the `amqp` section: `url` is required and starts with `amqp://` or `amqps://`; \
             `connect-timeout`, `publish-timeout`, `heartbeat` and `shutdown-timeout` are \
             durations such as `5s` above zero; `prefetch` is a number from 1 to 65535; \
             `connect-on-startup` and `declare` are `true` or `false`; `ssl-bundle` is a string.",
        ))
    }
}

/// The report of a bean that could not be built, by the kind of error.
fn build_failure(error: AmqpError) -> FailureAnalysis {
    let action = match error {
        AmqpError::InvalidUrl => {
            "Set `amqp.url` to a URL such as `amqp://host:5672/%2f`, or `amqps://` for TLS. \
             Percent-encode special characters in the user and password. The URL is not shown \
             because it can contain a password."
        }
        AmqpError::BundleWithoutTls => {
            "Use an `amqps://` URL in `amqp.url`, or remove `amqp.ssl-bundle`."
        }
        AmqpError::Tls => {
            "Check the bundle that `amqp.ssl-bundle` names: it needs a usable trust store or \
             client certificate."
        }
        AmqpError::DuplicateQueue => {
            "Give every `#[amqp_listener]` a queue of its own: two listeners are on the same queue."
        }
        _ => {
            "Check the `#[amqp_listener]` attributes: queue and exchange names must not be empty, \
             and queue, exchange and routing key names hold at most 255 bytes (`<queue>.dlq` \
             included)."
        }
    };
    FailureAnalysis::new(format!("AMQP cannot be set up: {error}."), action)
}

/// Recognises a failure of the declarations, the check or the subscriptions at start. The report
/// names the key to change and never shows the URL.
pub(crate) struct AmqpStartAnalyzer;

impl FailureAnalyzer for AmqpStartAnalyzer {
    fn analyze(&self, failure: &StartupError) -> Option<FailureAnalysis> {
        const UNREACHABLE: &str = "Check the URL in `amqp.url` (scheme, host, port and virtual \
             host), the network path to the broker and the credentials. Set \
             `amqp.connect-on-startup = false` to start without the broker.";
        let (description, action) = match failure.find_cause::<AmqpStartError>()?.0 {
            AmqpError::Connect => (
                "The AMQP broker is not reachable: no connection could be made during the start, \
                 or the broker refused it.",
                UNREACHABLE,
            ),
            AmqpError::Timeout => (
                "The AMQP broker is not reachable: it did not answer in time during the start \
                 (`amqp.connect-timeout` limits each step).",
                UNREACHABLE,
            ),
            AmqpError::InvalidUrl => (
                "The URL in `amqp.url` is not a usable AMQP URL.",
                "Set `amqp.url` to a URL such as `amqp://host:5672/%2f`, or `amqps://` for TLS. \
                 Percent-encode special characters in the user and password. The URL is not \
                 shown because it can contain a password.",
            ),
            AmqpError::Tls | AmqpError::BundleWithoutTls => (
                "The TLS configuration of AMQP is unusable.",
                "Use an `amqps://` URL in `amqp.url` with `amqp.ssl-bundle`, or remove \
                 `amqp.ssl-bundle`.",
            ),
            // The broker's answer is not kept, and a lost connection looks the same.
            AmqpError::Declaration => (
                "A queue, exchange or binding could not be declared: a queue or exchange may \
                 exist with other arguments, or the connection was lost while declaring.",
                "Compare the queues and exchanges of the broker with the listeners, and delete \
                 or migrate the ones that differ. When the broker's setup is managed outside the \
                 application, set `amqp.declare` to `false`.",
            ),
            AmqpError::Subscribe => (
                "A queue could not be subscribed to: it may be missing or may not be read, or \
                 the connection was lost.",
                "With `amqp.declare` set to `false`, create the queue on the broker; with `true` \
                 the application declares it. Check the permissions of the user in `amqp.url`.",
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
    use oxbloom_messaging::amqp::ListenerContainer;

    fn analyze(
        analyzer: &dyn FailureAnalyzer,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Option<FailureAnalysis> {
        analyzer.analyze(&StartupError::new(StartupPhase::Container, source))
    }

    #[test]
    fn an_invalid_amqp_key_is_named_and_the_message_is_not() {
        let di: DiError = ConfigError::invalid("amqp.url", "hunter2").into();
        let a = analyze(&AmqpConfigAnalyzer, di).unwrap();
        assert_eq!(
            a.description(),
            "The AMQP configuration key `amqp.url` is not valid."
        );
        assert!(!a.to_string().contains("hunter2"));
    }

    #[test]
    fn every_build_error_says_what_to_change() {
        for (error, part) in [
            (AmqpError::Tls, "`amqp.ssl-bundle`"),
            (AmqpError::InvalidUrl, "`amqp.url`"),
            (AmqpError::BundleWithoutTls, "`amqps://`"),
            (AmqpError::DuplicateQueue, "queue of its own"),
            (AmqpError::Declaration, "255 bytes"),
        ] {
            let di = DiError::creation_from::<ListenerContainer>(AmqpBuildError(error));
            let a = analyze(&AmqpConfigAnalyzer, di).unwrap();
            assert!(a.action().unwrap().contains(part), "{a}");
        }
    }

    #[test]
    fn every_start_error_names_the_key_to_change() {
        for (error, key) in [
            (AmqpError::Connect, "`amqp.url`"),
            (AmqpError::Timeout, "`amqp.url`"),
            (AmqpError::InvalidUrl, "`amqp.url`"),
            (AmqpError::BundleWithoutTls, "`amqp.ssl-bundle`"),
            (AmqpError::Declaration, "`amqp.declare`"),
            (AmqpError::Subscribe, "`amqp.declare`"),
        ] {
            let error = ServiceError::new(AmqpStartError(error));
            let a = analyze(&AmqpStartAnalyzer, error).unwrap();
            assert!(a.action().unwrap().contains(key), "{a}");
        }
    }

    #[test]
    fn a_failed_declaration_does_not_claim_a_mismatch() {
        let error = ServiceError::new(AmqpStartError(AmqpError::Declaration));
        let a = analyze(&AmqpStartAnalyzer, error).unwrap();
        assert!(a.description().contains("may exist"), "{a}");
        assert!(a.description().contains("connection was lost"), "{a}");
    }

    #[test]
    fn other_keys_and_errors_are_none() {
        let other = ConfigError::invalid("amqp-cluster.url", "x");
        assert!(analyze(&AmqpConfigAnalyzer, other).is_none());
        // An error of the application's own publishing is not a failed start.
        assert!(analyze(&AmqpStartAnalyzer, AmqpError::Connect).is_none());
        assert!(analyze(&AmqpConfigAnalyzer, AmqpError::Connect).is_none());
    }
}
