//! The AI analyzer: an invalid `ai` key, a provider that cannot be built and two providers with
//! one name.

use oxbloom_ai::{BuildError, DuplicateEmbeddingName, DuplicateName};
use oxbloom_config::ConfigError;

use crate::autoconfigure::AiBuildError;
use crate::error::StartupError;
use crate::failure::{FailureAnalysis, FailureAnalyzer};

/// Recognises a `ConfigError::Invalid` for a key under `ai`, a provider whose adapter could not
/// be built, a `DuplicateName` and a `DuplicateEmbeddingName`, anywhere in the cause chain. The report names the key and leaves
/// out the configuration error's message, so no value can reach it, except for the messages of the
/// `ssl-bundle` keys: these are fixed texts that list the names of the available bundles at most.
pub(crate) struct AiConfigAnalyzer;

impl FailureAnalyzer for AiConfigAnalyzer {
    fn analyze(&self, failure: &StartupError) -> Option<FailureAnalysis> {
        if let Some(AiBuildError { prefix, error }) = failure.find_cause::<AiBuildError>() {
            return Some(build_failure(prefix, *error));
        }
        if let Some(DuplicateName { name, .. }) = failure.find_cause::<DuplicateName>() {
            return Some(FailureAnalysis::new(
                format!("Two AI providers have the name `{name}`."),
                "Give every provider a name of its own: the names under `ai.providers`, \
                 `default` for the keys of `ai` itself, and the names that the \
                 `ChatModelSource` beans return.",
            ));
        }
        if let Some(DuplicateEmbeddingName { name, .. }) =
            failure.find_cause::<DuplicateEmbeddingName>()
        {
            return Some(FailureAnalysis::new(
                format!("Two AI embedding providers have the name `{name}`."),
                "Give every embedding provider a name of its own: the names under \
                 `ai.embeddings.providers`, `default` for the keys of `ai.embeddings` itself, and \
                 the names that the `EmbeddingModelSource` beans return.",
            ));
        }
        let ConfigError::Invalid { key, message, .. } = failure.find_cause::<ConfigError>()? else {
            return None;
        };
        if key != "ai" && !key.starts_with("ai.") {
            return None;
        }
        if key.ends_with(".ssl-bundle") {
            return Some(FailureAnalysis::new(
                format!("The AI key `{key}` is not usable ({message})."),
                format!(
                    "Set `{key}` to the name of a bundle defined under `ssl.bundle.pem.<name>` \
                     or `ssl.bundle.pkcs12.<name>` (this needs the `ssl` feature), or remove it \
                     to use the platform certificate verifier."
                ),
            ));
        }
        // `AiSettings` names an unknown key in full and gives this message.
        let description = if message == "unknown key" {
            format!("The AI configuration key `{key}` is unknown.")
        } else {
            format!("The AI configuration key `{key}` is not valid.")
        };
        if key == "ai.embeddings" || key.starts_with("ai.embeddings.") {
            return Some(FailureAnalysis::new(
                description,
                "Fix the `ai.embeddings` section. Every provider needs `kind` (`openai`) and \
                 `model`. An `api-key` is not blank and has visible ASCII characters, spaces and \
                 tabs only, so no line break. `base-url` is an `https` URL, or `http` to a \
                 loopback host, without user info, query or fragment; `timeout` is a duration \
                 such as `60s` above zero; `max-retries` is at most 10; `max-response-bytes` and \
                 `dimensions` are above zero; `max-batch-size` is from 1 to 2048. A name under \
                 `ai.embeddings.providers` has lowercase letters, digits and `-`, and is not \
                 `default`.",
            ));
        }
        Some(FailureAnalysis::new(
            description,
            "Fix the `ai` section. Every provider needs `kind` (`anthropic` or `openai`) and \
             `model`, and `anthropic` needs `api-key`. An `api-key` is not blank and has visible \
             ASCII characters, spaces and tabs only, so no line break. `base-url` is an `https` \
             URL, or `http` to a loopback host, without user info, query or fragment; `timeout` is a duration \
             such as `60s` above zero; `max-retries` is at most 10; `max-tokens` and \
             `max-response-bytes` are above zero; `max-tokens-field` (only `openai`) is \
             `max_tokens` or `max_completion_tokens`; `effort` (only `anthropic`) is `low`, \
             `medium`, `high`, `xhigh` or `max`; `refusal-fallback` (only `anthropic`) is `true` \
             or `false`. A name under `ai.providers` has lowercase letters, digits and `-`, and \
             is not `default`.",
        ))
    }
}

/// The report of a provider at `prefix` whose adapter could not be built.
fn build_failure(prefix: &str, error: BuildError) -> FailureAnalysis {
    match error {
        BuildError::FeatureOff => FailureAnalysis::new(
            format!("The adapter for the kind of `{prefix}.kind` is not part of this build."),
            "Turn on the feature of `oxbloom-ai` with the name of the kind, `openai` or \
             `anthropic` (embeddings need `openai`), in the `Cargo.toml` of the application, or change the kind.",
        ),
        _ => FailureAnalysis::new(
            format!("The client of the AI provider `{prefix}` cannot be built."),
            format!(
                "Check the keys of `{prefix}`, `ssl-bundle` first. Without a bundle the client \
                 needs the root certificates of the platform."
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::StartupPhase;
    use oxbloom_ai::AiModels;
    use oxbloom_di::DiError;

    fn analyze(source: impl std::error::Error + Send + Sync + 'static) -> Option<FailureAnalysis> {
        AiConfigAnalyzer.analyze(&StartupError::new(StartupPhase::Container, source))
    }

    #[test]
    fn an_invalid_ai_key_is_named_and_the_message_is_not() {
        let di: DiError = ConfigError::invalid("ai.api-key", "hunter2").into();
        let a = analyze(di).unwrap();
        assert_eq!(
            a.description(),
            "The AI configuration key `ai.api-key` is not valid."
        );
        assert!(!a.to_string().contains("hunter2"));
    }

    #[test]
    fn a_build_error_names_the_key_of_the_provider() {
        for (error, part) in [
            (BuildError::FeatureOff, "`ai.providers.local.kind`"),
            (BuildError::Client, "`ai.providers.local`"),
        ] {
            let prefix = "ai.providers.local".to_owned();
            let di = DiError::creation_from::<AiModels>(AiBuildError { prefix, error });
            let a = analyze(di).unwrap();
            assert!(a.description().contains(part), "{a}");
        }
    }

    #[test]
    fn other_keys_and_errors_are_none() {
        assert!(analyze(ConfigError::invalid("aid.url", "x")).is_none());
        assert!(analyze(ConfigError::invalid("kafka.ssl-bundle", "x")).is_none());
        assert!(analyze(std::fmt::Error).is_none());
    }
}
