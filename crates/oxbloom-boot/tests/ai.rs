//! `AiAutoConfiguration`: the registry of the `ai.*` keys and of the application's
//! `ChatModelSource` beans, and the failure reports. No test calls a provider.

use std::sync::Arc;

use oxbloom_ai::{
    AiEmbeddings, AiError, AiModels, ChatModel, ChatModelSource, ChatRequest, ChatResponse,
    DuplicateName, EmbeddingModel, EmbeddingModelSource, EmbeddingRequest, EmbeddingResponse,
    NamedChatModel, NamedEmbeddingModel,
};
use oxbloom_boot::{
    AiAutoConfiguration, AutoConfiguration, SslAutoConfiguration, StartupPhase, async_trait,
    auto_configurations,
};
use oxbloom_config::ConfigError;
use oxbloom_di::ContainerBuilder;
use oxbloom_test::{ContextRunner, FailureView};

/// The API key of these tests; no report or output may contain it.
const SECRET: &str = "sk-s3cret";

/// `ai` on Anthropic and `ai.providers.local` on a local OpenAI-compatible server. Keys of
/// `ai.providers.local` can follow.
fn two_providers() -> String {
    format!(
        "[ai]\nkind = \"anthropic\"\nmodel = \"m\"\napi-key = \"{SECRET}\"\n\
         [ai.providers.local]\nkind = \"openai\"\nmodel = \"l\"\n"
    )
}

struct Silent(&'static str);

#[async_trait]
impl ChatModel for Silent {
    async fn chat(&self, _: ChatRequest) -> Result<ChatResponse, AiError> {
        Err(AiError::Unsupported)
    }

    fn model(&self) -> Option<&str> {
        Some(self.0)
    }
}

fn named(names: &[&'static str]) -> Vec<NamedChatModel> {
    names
        .iter()
        .map(|name| NamedChatModel::new(*name, Arc::new(Silent(name))))
        .collect()
}

struct First(&'static [&'static str]);

impl ChatModelSource for First {
    fn chat_models(&self) -> Vec<NamedChatModel> {
        named(self.0)
    }
}

struct Second(&'static [&'static str]);

impl ChatModelSource for Second {
    fn chat_models(&self) -> Vec<NamedChatModel> {
        named(self.0)
    }
}

fn first(
    names: &'static [&'static str],
) -> impl FnOnce(ContainerBuilder) -> ContainerBuilder + Send + 'static {
    move |b| {
        b.instance(First(names))
            .provides(|s: Arc<First>| -> Arc<dyn ChatModelSource> { s })
    }
}

fn runner(toml: impl Into<String>) -> ContextRunner {
    ContextRunner::new()
        .config_str(toml)
        .auto_configuration::<AiAutoConfiguration>()
}

/// The report of the failed boot; checks that neither it, the output nor any error of the chain
/// holds the key of [`two_providers`] or a text of `forbidden`.
fn report(view: &FailureView<'_>, forbidden: &[&str]) -> String {
    let report = view.error().analysis().expect("a report").to_string();
    let mut texts = vec![report.clone(), view.output().contents()];
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(view.error());
    while let Some(error) = cause {
        texts.push(error.to_string());
        texts.push(format!("{error:?}"));
        cause = error.source();
    }
    for text in texts {
        for forbidden in forbidden.iter().chain([&SECRET]) {
            assert!(!text.contains(forbidden), "{text}");
        }
    }
    report
}

#[tokio::test]
async fn registers_the_configured_providers() {
    runner(two_providers())
        .run(|view| {
            let models = view.get::<AiModels>().unwrap();
            assert_eq!(models.names().collect::<Vec<_>>(), ["default", "local"]);
            let default = models.default_model().unwrap();
            assert_eq!((default.kind(), default.model()), ("anthropic", Some("m")));
            let local = models.get("local").unwrap();
            assert_eq!((local.kind(), local.model()), ("openai", Some("l")));
        })
        .await;
}

#[tokio::test]
async fn no_ai_section_and_no_source_gives_an_empty_registry() {
    runner("")
        .run(|view| assert_eq!(view.get::<AiModels>().unwrap().names().count(), 0))
        .await;
}

#[tokio::test]
async fn two_sources_with_two_providers_each_all_register() {
    runner("")
        .configure(first(&["a", "b"]))
        .configure(|b| {
            b.instance(Second(&["c", "d"]))
                .provides(|s: Arc<Second>| -> Arc<dyn ChatModelSource> { s })
        })
        .run(|view| {
            let models = view.get::<AiModels>().unwrap();
            assert_eq!(models.names().collect::<Vec<_>>(), ["a", "b", "c", "d"]);
        })
        .await;
}

#[tokio::test]
async fn sources_join_the_configured_providers() {
    runner(two_providers())
        .configure(first(&["own"]))
        .run(|view| {
            let models = view.get::<AiModels>().unwrap();
            assert_eq!(
                models.names().collect::<Vec<_>>(),
                ["default", "local", "own"]
            );
        })
        .await;
}

#[tokio::test]
async fn a_source_may_be_default_without_an_ai_section() {
    runner("")
        .configure(first(&["default"]))
        .run(|view| {
            let models = view.get::<AiModels>().unwrap();
            assert_eq!(models.default_model().unwrap().model(), Some("default"));
        })
        .await;
}

#[tokio::test]
async fn a_name_clash_fails_the_boot() {
    runner(two_providers())
        .configure(first(&["local"]))
        .run_failing(|view| {
            assert_eq!(view.error().phase(), StartupPhase::Container);
            let clash = view.error().find_cause::<DuplicateName>().unwrap();
            assert_eq!(clash.name, "local");
            let report = report(view, &[]);
            assert!(report.contains("`local`"), "{report}");
            assert!(report.contains("`ChatModelSource`"), "{report}");
        })
        .await;
}

#[tokio::test]
async fn a_bad_key_fails_the_boot_with_a_report() {
    for (extra, key, value) in [
        (
            "api-key = \"sk-hidden\\n\"",
            "`ai.providers.local.api-key`",
            "hidden",
        ),
        (
            "base-url = \"http://hidden.example/v1\"",
            "`ai.providers.local.base-url`",
            "hidden",
        ),
        (
            "timeout = \"hidden\"",
            "`ai.providers.local.timeout`",
            "hidden",
        ),
        (
            "effort = \"hidden\"",
            "`ai.providers.local.effort`",
            "hidden",
        ),
        (
            "colour = \"hidden\"",
            "`ai.providers.local.colour` is unknown",
            "hidden",
        ),
    ] {
        runner(format!("{}{extra}\n", two_providers()))
            .run_failing(move |view| {
                assert!(view.error().find_cause::<ConfigError>().is_some());
                let report = report(view, &[value]);
                assert!(report.contains(key), "{report}");
            })
            .await;
    }
}

fn bundle() -> String {
    let ca = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])
        .unwrap()
        .cert
        .pem();
    format!("[ssl.bundle.pem.llm]\ntrust = '''\n{ca}'''\n")
}

#[tokio::test]
async fn an_unknown_ssl_bundle_fails_the_boot() {
    runner(format!(
        "{}ssl-bundle = \"nope\"\n{}",
        two_providers(),
        bundle()
    ))
    // Listed last on purpose: the bundles must still be there.
    .auto_configuration::<SslAutoConfiguration>()
    .run_failing(|view| {
        let report = report(view, &["nope", "BEGIN CERTIFICATE"]);
        assert!(
            report.contains(
                "The AI key `ai.providers.local.ssl-bundle` is not usable (names an SSL bundle \
                 that does not exist; available bundles: llm)."
            ),
            "{report}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_known_ssl_bundle_is_used() {
    runner(format!(
        "{}ssl-bundle = \"llm\"\n{}",
        two_providers(),
        bundle()
    ))
    .auto_configuration::<SslAutoConfiguration>()
    .run(|view| assert!(view.get::<AiModels>().unwrap().get("local").is_some()))
    .await;
}

#[tokio::test]
async fn the_applications_own_registry_wins() {
    runner(two_providers())
        .configure(|b| b.instance(AiModels::new(named(&["mine"])).unwrap()))
        .run(|view| {
            let models = view.get::<AiModels>().unwrap();
            assert_eq!(models.names().collect::<Vec<_>>(), ["mine"]);
        })
        .await;
}

#[tokio::test]
async fn the_list_of_boot_contains_it() {
    ContextRunner::new()
        .config_str(two_providers())
        .auto_configurations(auto_configurations())
        .run(|view| assert_eq!(view.get::<AiModels>().unwrap().names().count(), 2))
        .await;
}

#[test]
fn the_property_metadata_lists_every_key() {
    let keys: Vec<_> = AiAutoConfiguration::properties()
        .iter()
        .map(|p| p.key)
        .collect();
    let expected: Vec<_> = oxbloom_ai::PROPERTIES.iter().map(|p| p.0).collect();
    assert_eq!(keys, expected);
}

/// `ai.embeddings` and a named embedding provider, without a chat provider.
fn embeddings() -> String {
    format!(
        "[ai.embeddings]\nkind = \"openai\"\nmodel = \"e\"\napi-key = \"{SECRET}\"\n\
         [ai.embeddings.providers.local]\nkind = \"openai\"\nmodel = \"n\"\n"
    )
}

struct Vectors(&'static [&'static str]);

#[async_trait]
impl EmbeddingModel for Vectors {
    async fn embed(&self, _: EmbeddingRequest) -> Result<EmbeddingResponse, AiError> {
        Err(AiError::Unsupported)
    }
}

impl EmbeddingModelSource for Vectors {
    fn embedding_models(&self) -> Vec<NamedEmbeddingModel> {
        self.0
            .iter()
            .map(|name| NamedEmbeddingModel::new(*name, Arc::new(Vectors(&[]))))
            .collect()
    }
}

fn vectors(
    names: &'static [&'static str],
) -> impl FnOnce(ContainerBuilder) -> ContainerBuilder + Send + 'static {
    move |b| {
        b.instance(Vectors(names))
            .provides(|s: Arc<Vectors>| -> Arc<dyn EmbeddingModelSource> { s })
    }
}

#[tokio::test]
async fn registers_the_embedding_providers_and_sources() {
    runner(embeddings())
        .configure(vectors(&["own"]))
        .run(|view| {
            let models = view.get::<AiEmbeddings>().unwrap();
            assert_eq!(
                models.names().collect::<Vec<_>>(),
                ["default", "local", "own"]
            );
            let default = models.default_model().unwrap();
            assert_eq!((default.kind(), default.model()), ("openai", Some("e")));
            // Embeddings alone: the chat registry is there and empty.
            assert_eq!(view.get::<AiModels>().unwrap().names().count(), 0);
        })
        .await;
}

#[tokio::test]
async fn the_applications_own_embedding_registry_wins() {
    runner(embeddings())
        .configure(|b| b.instance(AiEmbeddings::new(Vec::new()).unwrap()))
        .run(|view| assert_eq!(view.get::<AiEmbeddings>().unwrap().names().count(), 0))
        .await;
}

#[tokio::test]
async fn a_bad_embedding_key_is_explained() {
    for (line, key) in [
        (
            "max-batch-size = 0",
            "`ai.embeddings.providers.local.max-batch-size`",
        ),
        (
            "colour = \"hidden\"",
            "`ai.embeddings.providers.local.colour` is unknown",
        ),
    ] {
        runner(format!("{}{line}\n", embeddings()))
            .run_failing(move |view| {
                let report = report(view, &["hidden"]);
                assert!(report.contains(key), "{report}");
                assert!(report.contains("`max-batch-size`"), "{report}");
                assert!(!report.contains("refusal-fallback"), "{report}");
            })
            .await;
    }
}

#[tokio::test]
async fn an_embedding_name_clash_is_explained() {
    runner(embeddings())
        .configure(vectors(&["local"]))
        .run_failing(|view| {
            let report = report(view, &[]);
            assert!(report.contains("`local`"), "{report}");
            assert!(report.contains("`EmbeddingModelSource`"), "{report}");
        })
        .await;
}

#[tokio::test]
async fn an_embedding_ssl_bundle_is_resolved() {
    runner(format!(
        "{}ssl-bundle = \"llm\"\n{}",
        embeddings(),
        bundle()
    ))
    .auto_configuration::<SslAutoConfiguration>()
    .run(|view| assert!(view.get::<AiEmbeddings>().unwrap().get("local").is_some()))
    .await;
    runner(format!(
        "{}ssl-bundle = \"nope\"\n{}",
        embeddings(),
        bundle()
    ))
    .auto_configuration::<SslAutoConfiguration>()
    .run_failing(|view| {
        let report = report(view, &["nope", "BEGIN CERTIFICATE"]);
        assert!(
            report.contains("`ai.embeddings.providers.local.ssl-bundle`"),
            "{report}"
        );
    })
    .await;
}
