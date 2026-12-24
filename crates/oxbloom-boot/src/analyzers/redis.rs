//! The Redis analyzers: an invalid `redis` key or a client that cannot be built, and a server
//! that is not reachable at start.

use oxbloom_config::ConfigError;
use oxbloom_redis::RedisError;

use crate::autoconfigure::{RedisBuildError, RedisUnreachable};
use crate::error::StartupError;
use crate::failure::{FailureAnalysis, FailureAnalyzer};

/// Recognises a `ConfigError::Invalid` for a key under `redis` anywhere in the cause chain, and a
/// client that could not be built. The report names the key with a fixed text and leaves out the
/// configuration error's message, so no value can reach it, except for the
/// name of an unknown key and the messages of `redis.ssl-bundle`, which are fixed texts that list
/// bundle names at most.
pub(crate) struct RedisConfigAnalyzer;

impl FailureAnalyzer for RedisConfigAnalyzer {
    fn analyze(&self, failure: &StartupError) -> Option<FailureAnalysis> {
        if let Some(build) = failure.find_cause::<RedisBuildError>() {
            return Some(build_failure(build.0));
        }
        let ConfigError::Invalid { key, message, .. } = failure.find_cause::<ConfigError>()? else {
            return None;
        };
        if key != "redis" && !key.starts_with("redis.") {
            return None;
        }
        if key == "redis.ssl-bundle" {
            return Some(FailureAnalysis::new(
                format!("The Redis key `{key}` is not usable ({message})."),
                "Set it to the name of a bundle defined under `ssl.bundle.pem.<name>` or \
                 `ssl.bundle.pkcs12.<name>` (this needs the `ssl` feature), or remove it.",
            ));
        }
        let description = match super::unknown_field(message) {
            Some(field) => format!("The Redis configuration key `{key}.{field}` is unknown."),
            None => format!("The Redis configuration key `{key}` is not valid."),
        };
        Some(FailureAnalysis::new(
            description,
            "Fix the `redis` section: `url` is required and starts with `redis://` or \
             `rediss://`; `connect-timeout` and `command-timeout` are durations such as `5s` \
             above zero; `connect-on-startup` is `true` or `false`; `ssl-bundle` and \
             `session.key-prefix` are strings.",
        ))
    }
}

/// The report of a client that could not be built, by the kind of error.
fn build_failure(error: RedisError) -> FailureAnalysis {
    let description = format!("The Redis connection of `redis.url` cannot be built: {error}.");
    let action = match error {
        RedisError::Tls => {
            "Check the bundle that `redis.ssl-bundle` names: it needs a usable trust store or \
             client certificate."
        }
        RedisError::InsecureTls => {
            "Remove the fragment from `redis.url`. To trust a private certificate authority, name \
             a bundle with its certificate in `redis.ssl-bundle`."
        }
        RedisError::BundleWithoutTls => {
            "Use a `rediss://` URL in `redis.url`, or remove `redis.ssl-bundle`."
        }
        RedisError::Unreachable => {
            "Build the application on a Tokio runtime: the connection is created while the \
             container is built and needs the runtime."
        }
        _ => {
            "Set `redis.url` to a URL such as `redis://host:6379/0`, or `rediss://` for TLS. \
             Percent-encode special characters in the user and password. The URL is not shown \
             because it can contain a password."
        }
    };
    FailureAnalysis::new(description, action)
}

/// Recognises a failed check at start. The report names `redis.url` and never shows the URL.
pub(crate) struct RedisUnreachableAnalyzer;

impl FailureAnalyzer for RedisUnreachableAnalyzer {
    fn analyze(&self, failure: &StartupError) -> Option<FailureAnalysis> {
        let unreachable = failure.find_cause::<RedisUnreachable>()?;
        let description = match unreachable.0 {
            RedisError::TimedOut => {
                "Redis is not reachable: the server did not answer in time during the start-up \
                 check (`redis.connect-timeout` limits the check and `redis.command-timeout` the \
                 reply)."
            }
            _ => {
                "Redis is not reachable: no connection could be made during the start-up check, \
                 or the server refused it."
            }
        };
        Some(FailureAnalysis::new(
            description,
            "Check the URL in `redis.url` (scheme, host, port and database number), the network \
             path to the server and the credentials. Set `redis.connect-on-startup = false` to \
             start without connecting.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ServiceError, StartupPhase};
    use oxbloom_di::DiError;
    use oxbloom_redis::RedisClient;

    fn analyze(
        analyzer: &dyn FailureAnalyzer,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Option<FailureAnalysis> {
        analyzer.analyze(&StartupError::new(StartupPhase::Container, source))
    }

    #[test]
    fn an_invalid_redis_key_is_named_and_the_message_is_not() {
        let di: DiError = ConfigError::invalid("redis.url", "hunter2").into();
        let a = analyze(&RedisConfigAnalyzer, di).unwrap();
        assert_eq!(
            a.description(),
            "The Redis configuration key `redis.url` is not valid."
        );
        assert!(!a.to_string().contains("hunter2"));
    }

    #[test]
    fn every_build_error_names_the_key_to_change() {
        for (error, key) in [
            (RedisError::Url, "`redis.url`"),
            (RedisError::InsecureTls, "`redis.url`"),
            (RedisError::Tls, "`redis.ssl-bundle`"),
            (RedisError::BundleWithoutTls, "`redis.ssl-bundle`"),
            (RedisError::Unreachable, "Tokio runtime"),
        ] {
            let di = DiError::creation_from::<RedisClient>(RedisBuildError(error));
            let a = analyze(&RedisConfigAnalyzer, di).unwrap();
            assert!(a.action().unwrap().contains(key), "{a}");
        }
    }

    #[test]
    fn a_failed_check_says_whether_the_server_was_silent() {
        let report = |error| {
            let error = ServiceError::new(RedisUnreachable(error));
            analyze(&RedisUnreachableAnalyzer, error).unwrap()
        };
        let silent = report(RedisError::TimedOut);
        assert!(silent.description().contains("`redis.connect-timeout`"));
        assert!(silent.description().contains("`redis.command-timeout`"));
        let refused = report(RedisError::Unreachable);
        assert!(refused.description().contains("no connection"));
        for a in [silent, refused] {
            assert!(a.action().unwrap().contains("`redis.url`"), "{a}");
        }
    }

    #[test]
    fn other_keys_and_errors_are_none() {
        let other = ConfigError::invalid("redis-cluster.url", "x");
        assert!(analyze(&RedisConfigAnalyzer, other).is_none());
        // An error of the application's own Redis use is not a failed check.
        assert!(analyze(&RedisUnreachableAnalyzer, RedisError::Unreachable).is_none());
        assert!(analyze(&RedisConfigAnalyzer, RedisError::Unreachable).is_none());
    }
}
