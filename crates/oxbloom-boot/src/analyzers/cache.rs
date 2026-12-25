//! The cache analyzer: an invalid `cache` key.

use oxbloom_config::ConfigError;

use crate::error::StartupError;
use crate::failure::{FailureAnalysis, FailureAnalyzer};

/// Recognises a `ConfigError::Invalid` for a key under `cache` anywhere in the cause chain. The
/// report names the key and leaves out the configuration error's message, so no value can reach
/// it, except for the name of an unknown key and the messages of `cache.type`, which are fixed
/// texts.
pub(crate) struct CacheConfigAnalyzer;

impl FailureAnalyzer for CacheConfigAnalyzer {
    fn analyze(&self, failure: &StartupError) -> Option<FailureAnalysis> {
        let ConfigError::Invalid { key, message, .. } = failure.find_cause::<ConfigError>()? else {
            return None;
        };
        if key != "cache" && !key.starts_with("cache.") {
            return None;
        }
        let description = if key == "cache.type" {
            format!("The cache configuration key `{key}` is not usable ({message}).")
        } else if let Some(field) = super::unknown_field(message) {
            format!("The cache configuration key `{key}.{field}` is unknown.")
        } else {
            format!("The cache configuration key `{key}` is not valid.")
        };
        Some(FailureAnalysis::new(
            description,
            "Fix the `cache` section: `type` is `memory`, `redis` (needs the `cache-redis` \
             feature and a `redis` section) or `none`; `ttl` is a duration of at least 1ms; \
             `max-entries` is a number of at least 1; `redis.key-prefix` is a string. A cache \
             under `caches` takes `ttl` and `max-entries`.",
        ))
    }
}
