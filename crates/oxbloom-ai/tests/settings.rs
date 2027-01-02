//! The `ai.*` settings: defaults, errors and that no error holds a value.

use std::time::Duration;

use oxbloom_ai::{
    AiSettings, Effort, EmbeddingSettings, MaxTokensField, PROPERTIES, ProviderKind,
    ProviderSettings,
};
use oxbloom_config::{Config, ConfigError};

fn load(toml: &str) -> Result<AiSettings, ConfigError> {
    AiSettings::from_config(&Config::from_str(toml).expect("valid TOML"))
}

/// The default provider of `ai.*` with `lines` added.
fn default_of(lines: &str) -> ProviderSettings {
    let mut settings = load(&format!("[ai]\n{lines}")).expect("valid settings");
    settings.providers.remove(0)
}

fn openai(extra: &str) -> ProviderSettings {
    default_of(&format!("kind = \"openai\"\nmodel = \"m\"\n{extra}"))
}

fn anthropic(extra: &str) -> ProviderSettings {
    default_of(&format!(
        "kind = \"anthropic\"\nmodel = \"m\"\napi-key = \"k\"\n{extra}"
    ))
}

/// Loading `toml` fails at exactly `key`.
#[track_caller]
fn refused(toml: &str, key: &str) {
    match load(toml) {
        Err(ConfigError::Invalid { key: found, .. }) => assert_eq!(found, key, "{toml}"),
        other => panic!("{toml}: expected an error at {key}, got {other:?}"),
    }
}

/// An `openai` default provider with `line` is refused at `ai.<field>`.
#[track_caller]
fn openai_refuses(line: &str, field: &str) {
    refused(
        &format!("[ai]\nkind = \"openai\"\nmodel = \"m\"\n{line}"),
        &format!("ai.{field}"),
    );
}

#[test]
fn anthropic_defaults() {
    let p = anthropic("");
    assert_eq!(p.name, "default");
    assert_eq!(p.kind, ProviderKind::Anthropic);
    assert_eq!(p.model, "m");
    assert_eq!(p.api_key.as_ref().expect("key").expose(), "k");
    assert_eq!(p.base_url, "https://api.anthropic.com");
    assert_eq!(p.timeout, Duration::from_secs(600));
    assert_eq!(p.max_retries, 2);
    assert_eq!(p.max_tokens, Some(16_000));
    assert_eq!(p.max_tokens_field, MaxTokensField::MaxTokens);
    assert_eq!(p.max_response_bytes, 8 * 1024 * 1024);
    assert_eq!(p.ssl_bundle, None);
    assert_eq!(p.effort, None);
    assert!(p.refusal_fallback);
}

#[test]
fn openai_defaults() {
    let p = openai("");
    assert_eq!(p.kind, ProviderKind::OpenAi);
    assert!(p.api_key.is_none());
    assert_eq!(p.base_url, "https://api.openai.com/v1");
    assert_eq!(p.timeout, Duration::from_secs(120));
    assert_eq!(p.max_retries, 2);
    assert_eq!(p.max_tokens, None);
    assert_eq!(p.max_tokens_field, MaxTokensField::MaxCompletionTokens);
    assert_eq!(p.max_response_bytes, 8 * 1024 * 1024);
}

#[test]
fn every_key_is_read() {
    let p = anthropic(
        "base-url = \"https://proxy.example/anthropic/\"\ntimeout = \"3s\"\nmax-retries = 10\n\
         max-tokens = 7\nmax-response-bytes = 9\nssl-bundle = \"corp\"\neffort = \"xhigh\"\n\
         refusal-fallback = false",
    );
    assert_eq!(p.base_url, "https://proxy.example/anthropic");
    assert_eq!(p.timeout, Duration::from_secs(3));
    assert_eq!(p.max_retries, 10);
    assert_eq!(p.max_tokens, Some(7));
    assert_eq!(p.max_response_bytes, 9);
    assert_eq!(p.ssl_bundle.as_deref(), Some("corp"));
    assert_eq!(p.effort, Some(Effort::XHigh));
    assert!(!p.refusal_fallback);
}

#[test]
fn every_effort_is_read() {
    for (value, effort) in [
        ("low", Effort::Low),
        ("medium", Effort::Medium),
        ("high", Effort::High),
        ("xhigh", Effort::XHigh),
        ("max", Effort::Max),
    ] {
        let p = anthropic(&format!("effort = \"{value}\""));
        assert_eq!(p.effort, Some(effort), "{value}");
    }
}

#[test]
fn the_token_field_follows_the_host_unless_set() {
    let local = openai("base-url = \"http://localhost:11434/v1\"");
    assert_eq!(local.max_tokens_field, MaxTokensField::MaxTokens);
    let public = openai("base-url = \"https://API.OpenAI.com/v1\"");
    assert_eq!(public.max_tokens_field, MaxTokensField::MaxCompletionTokens);
    let lookalike = openai("base-url = \"https://api.openai.com.evil.example/v1\"");
    assert_eq!(lookalike.max_tokens_field, MaxTokensField::MaxTokens);
    let set = openai("max-tokens-field = \"max_tokens\"");
    assert_eq!(set.max_tokens_field, MaxTokensField::MaxTokens);
    let set =
        openai("base-url = \"https://h.example\"\nmax-tokens-field = \"max_completion_tokens\"");
    assert_eq!(set.max_tokens_field, MaxTokensField::MaxCompletionTokens);
}

#[test]
fn trailing_slashes_are_removed() {
    for url in ["https://h.example/v1/", "https://h.example/v1//"] {
        assert_eq!(
            openai(&format!("base-url = \"{url}\"")).base_url,
            "https://h.example/v1",
        );
    }
    assert_eq!(
        openai("base-url = \"https://h.example/\"").base_url,
        "https://h.example",
    );
}

#[test]
fn http_is_allowed_for_loopback_hosts_only() {
    for url in [
        "http://localhost:11434/v1",
        "http://LocalHost/v1",
        "http://127.0.0.1",
        "http://127.9.9.9:80",
        "http://[::1]:8080/v1",
    ] {
        assert!(
            openai(&format!("base-url = \"{url}\"")).is_loopback(),
            "{url}"
        );
    }
    assert!(openai("base-url = \"https://localhost\"").is_loopback());
    assert!(!openai("").is_loopback());
    // Only a host that is certain to stay on the machine may go without TLS, but none of these
    // may go through a proxy.
    for host in [
        "localhost.",
        "llm.localhost",
        "a.LLM.Localhost.",
        "0.0.0.0",
        "[::]",
        "[::ffff:127.0.0.1]",
        "[::ffff:0.0.0.0]",
    ] {
        let url = format!("base-url = \"https://{host}/v1\"");
        assert!(openai(&url).is_loopback(), "{host}");
        openai_refuses(&url.replace("https", "http"), "base-url");
    }
    for host in [
        "notlocalhost",
        "localhost.example",
        "localhost..",
        "10.0.0.1",
        "[::2]",
        "[::ffff:10.0.0.1]",
    ] {
        let url = format!("base-url = \"https://{host}/v1\"");
        assert!(!openai(&url).is_loopback(), "{host}");
    }
    for url in [
        "http://example.com",
        "http://10.0.0.1",
        "http://0.0.0.0",
        "http://[::2]",
        "http://localhost./v1",
    ] {
        openai_refuses(&format!("base-url = \"{url}\""), "base-url");
    }
}

#[test]
fn tricky_urls_are_refused() {
    for url in [
        "http://localhost:80@evil.example",
        "http://localhost.evil.example",
        "http://127.0.0.1.evil.example",
        r"http://evil.example\\@localhost",
        "https://user@h.example",
        "https://user:pw@h.example",
        "https://h.example/?q",
        "https://h.example/?",
        "https://h.example/#f",
        "ftp://h.example",
        "file:///etc/passwd",
        "localhost:11434",
        "/v1",
        "",
    ] {
        openai_refuses(&format!("base-url = '{url}'"), "base-url");
    }
}

#[test]
fn kind_and_model_are_required() {
    refused("[ai]\nmodel = \"m\"", "ai.kind");
    refused("[ai]\nkind = \"openai\"", "ai.model");
    refused("[ai]\nkind = \"openai\"\nmodel = \" \"", "ai.model");
    refused("[ai]\nkind = \"other\"\nmodel = \"m\"", "ai.kind");
    refused("[ai]\ntimeout = \"1s\"", "ai.kind");
    refused(
        "[ai.providers.x]\nkind = \"openai\"",
        "ai.providers.x.model",
    );
}

#[test]
fn anthropic_needs_a_key() {
    refused("[ai]\nkind = \"anthropic\"\nmodel = \"m\"", "ai.api-key");
}

#[test]
fn a_key_must_fit_a_header() {
    for key in [r#""""#, r#""   ""#, r#""a\nb""#, r#""a\u007f""#, r#""clé""#] {
        openai_refuses(&format!("api-key = {key}"), "api-key");
    }
}

#[test]
fn unknown_keys_are_refused() {
    openai_refuses("colour = 1", "colour");
    refused(
        "[ai.providers.x]\nkind = \"openai\"\nmodel = \"m\"\napi_kye = \"k\"",
        "ai.providers.x.api-kye",
    );
    refused(
        "[ai.providers.x]\nkind = \"openai\"\nmodel = \"m\"\n\
         [ai.providers.x.providers.y]\nkind = \"openai\"",
        "ai.providers.x.providers",
    );
}

#[test]
fn keys_of_the_other_kind_are_refused() {
    openai_refuses("effort = \"low\"", "effort");
    openai_refuses("refusal-fallback = true", "refusal-fallback");
    refused(
        "[ai]\nkind = \"anthropic\"\nmodel = \"m\"\napi-key = \"k\"\n\
         max-tokens-field = \"max_tokens\"",
        "ai.max-tokens-field",
    );
}

#[test]
fn bad_values_are_refused() {
    openai_refuses("timeout = \"0s\"", "timeout");
    openai_refuses("timeout = \"soon\"", "timeout");
    openai_refuses("max-response-bytes = 0", "max-response-bytes");
    openai_refuses("max-retries = 11", "max-retries");
    openai_refuses("max-tokens-field = \"tokens\"", "max-tokens-field");
    openai_refuses("ssl-bundle = \" \"", "ssl-bundle");
    refused(
        "[ai]\nkind = \"anthropic\"\nmodel = \"m\"\napi-key = \"k\"\neffort = \"huge\"",
        "ai.effort",
    );
}

#[test]
fn provider_names_are_checked() {
    refused(
        "[ai.providers.default]\nkind = \"openai\"\nmodel = \"m\"",
        "ai.providers.default",
    );
    for name in ["Local", "a_b", "a b"] {
        refused(
            &format!("[ai.providers.\"{name}\"]\nkind = \"openai\"\nmodel = \"m\""),
            &format!("ai.providers.{name}"),
        );
    }
}

#[test]
fn the_spec_example_loads() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(
        dir.path().join("application.toml"),
        r#"
[ai]
kind = "anthropic"
api-key = "${ANTHROPIC_API_KEY}"
model = "claude-opus-5-6"

[ai.providers.local]
kind = "openai"
base-url = "http://localhost:11434/v1"
model = "llama3.2"
"#,
    )
    .expect("write");
    let config = Config::builder()
        .dir(dir.path())
        .env_from([("ANTHROPIC_API_KEY".to_string(), "k".to_string())])
        .build()
        .expect("config");
    let providers = AiSettings::from_config(&config)
        .expect("settings")
        .providers;
    let names: Vec<_> = providers.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["default", "local"]);
    assert_eq!(providers[0].api_key.as_ref().expect("key").expose(), "k");
    assert_eq!(providers[0].config_prefix(), "ai");
    assert_eq!(providers[1].config_prefix(), "ai.providers.local");
}

#[test]
fn only_named_providers_is_valid() {
    let settings = load(
        "[ai.providers.b]\nkind = \"openai\"\nmodel = \"m\"\n\
         [ai.providers.a-1]\nkind = \"openai\"\nmodel = \"m\"",
    )
    .expect("settings");
    let names: Vec<_> = settings.providers.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["a-1", "b"]);
}

#[test]
fn no_ai_section_gives_no_providers() {
    assert!(load("").expect("settings").providers.is_empty());
    assert!(load("[ai]").expect("settings").providers.is_empty());
}

#[test]
fn errors_never_hold_the_value() {
    let head = "[ai]\nkind = \"openai\"\nmodel = \"m\"\n";
    for line in [
        "api-key = \"sk-SECRET\\n\"",
        "base-url = \"http://evil.example/SECRET\"",
        "base-url = \"https://u:SECRET@h.example\"",
        "base-url = \"https://h.example/?key=SECRET\"",
        "base-url = \"SECRET\"",
        "timeout = \"SECRET\"",
        "max-retries = \"SECRET\"",
        "max-tokens-field = \"SECRET\"",
        "effort = \"SECRET\"",
        "unknown = \"SECRET\"",
        "providers = \"SECRET\"",
    ] {
        let error = load(&format!("{head}{line}")).expect_err(line);
        let text = format!("{error} {error:?}");
        assert!(!text.contains("SECRET"), "{line}: {text}");
    }
}

#[test]
fn debug_output_hides_the_key() {
    let p = anthropic("").clone();
    let settings = load("[ai]\nkind = \"openai\"\nmodel = \"m\"\napi-key = \"sk-SECRET\"");
    let text = format!("{:?}", settings.expect("settings"));
    assert!(!text.contains("SECRET"), "{text}");
    assert!(format!("{p:?}").contains("[REDACTED]"));
}

#[test]
fn every_key_has_a_property() {
    let fields = [
        "kind",
        "model",
        "api-key",
        "base-url",
        "timeout",
        "max-retries",
        "max-tokens",
        "max-tokens-field",
        "stream-idle-timeout",
        "max-response-bytes",
        "ssl-bundle",
        "effort",
        "refusal-fallback",
    ];
    let embedding_fields = [
        "kind",
        "model",
        "api-key",
        "base-url",
        "timeout",
        "max-retries",
        "max-response-bytes",
        "ssl-bundle",
        "max-batch-size",
        "dimensions",
    ];
    let chat = ["ai", "ai.providers.<name>"]
        .iter()
        .flat_map(|prefix| fields.iter().map(move |field| format!("{prefix}.{field}")));
    let embeddings = ["ai.embeddings", "ai.embeddings.providers.<name>"]
        .iter()
        .flat_map(|prefix| {
            embedding_fields
                .iter()
                .map(move |field| format!("{prefix}.{field}"))
        });
    let expected: Vec<String> = chat.chain(embeddings).collect();
    let keys: Vec<_> = PROPERTIES.iter().map(|p| p.0).collect();
    assert_eq!(keys, expected);
}

#[test]
fn debug_output_holds_no_configured_text() {
    let settings = load(
        "[ai]\nkind = \"openai\"\nmodel = \"model-SECRET\"\nssl-bundle = \"bundle-SECRET\"\n\
         base-url = \"https://gateway.example/t/token-SECRET/v1\"",
    )
    .expect("settings");
    for text in [
        format!("{settings:?}"),
        format!("{:?}", settings.providers[0]),
    ] {
        assert!(!text.contains("SECRET"), "{text}");
        assert!(!text.contains("gateway.example"), "{text}");
        assert!(
            text.contains("default") && text.contains("OpenAi"),
            "{text}"
        );
    }
}

#[test]
fn zero_max_tokens_is_refused() {
    openai_refuses("max-tokens = 0", "max-tokens");
    refused(
        "[ai.providers.x]\nkind = \"anthropic\"\nmodel = \"m\"\napi-key = \"k\"\nmax-tokens = 0",
        "ai.providers.x.max-tokens",
    );
}

/// The limit that the documentation of `AiSettings` names.
#[test]
fn an_environment_override_cannot_spell_a_dashed_name() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(
        dir.path().join("application.toml"),
        "[ai.providers.my-llm]\nkind = \"openai\"\nmodel = \"m\"\n",
    )
    .expect("write");
    let config = Config::builder()
        .dir(dir.path())
        .env_from([(
            "APP_AI__PROVIDERS__MY_LLM__API_KEY".to_string(),
            "k".to_string(),
        )])
        .build()
        .expect("config");
    let error = AiSettings::from_config(&config).expect_err("refused");
    assert!(error.to_string().contains("ai.providers.my_llm"), "{error}");
}

#[test]
fn stream_idle_timeout_defaults_to_60s_and_is_read() {
    assert_eq!(openai("").stream_idle_timeout, Duration::from_secs(60));
    assert_eq!(anthropic("").stream_idle_timeout, Duration::from_secs(60));
    let p = openai("stream-idle-timeout = \"5s\"");
    assert_eq!(p.stream_idle_timeout, Duration::from_secs(5));
}

#[test]
fn a_zero_stream_idle_timeout_is_refused() {
    openai_refuses("stream-idle-timeout = \"0s\"", "stream-idle-timeout");
}

#[test]
fn stream_idle_timeout_is_listed() {
    for key in [
        "ai.stream-idle-timeout",
        "ai.providers.<name>.stream-idle-timeout",
    ] {
        assert!(PROPERTIES.iter().any(|p| p.0 == key), "{key}");
    }
}

/// The default embedding provider with `lines` added.
fn embedding_of(lines: &str) -> EmbeddingSettings {
    let toml = format!("[ai.embeddings]\nkind = \"openai\"\nmodel = \"m\"\n{lines}");
    load(&toml).expect("valid settings").embeddings.remove(0)
}

#[test]
fn embeddings_have_their_own_defaults() {
    let settings = load("[ai.embeddings]\nkind = \"openai\"\nmodel = \"m\"").unwrap();
    assert!(settings.providers.is_empty());
    assert_eq!(settings.embeddings.len(), 1);
    let p = &settings.embeddings[0];
    assert_eq!(p.name, "default");
    assert_eq!(p.kind, ProviderKind::OpenAi);
    assert_eq!(p.model, "m");
    assert!(p.api_key.is_none());
    assert_eq!(p.base_url, "https://api.openai.com/v1");
    assert_eq!(p.timeout, Duration::from_secs(120));
    assert_eq!(p.max_retries, 2);
    assert_eq!(p.max_response_bytes, 8 * 1024 * 1024);
    assert_eq!(p.ssl_bundle, None);
    assert_eq!(p.max_batch_size, 32);
    assert_eq!(p.dimensions, None);
    assert_eq!(p.config_prefix(), "ai.embeddings");
    assert!(!p.is_loopback());
}

#[test]
fn every_embedding_key_is_read() {
    let p = embedding_of(
        "api-key = \"sk-SECRET\"\nbase-url = \"http://localhost:8080/v1/\"\ntimeout = \"3s\"\n\
         max-retries = 10\nmax-response-bytes = 100\nssl-bundle = \"bundle-SECRET\"\n\
         max-batch-size = 2048\ndimensions = 256",
    );
    assert_eq!(p.api_key.as_ref().expect("key").expose(), "sk-SECRET");
    assert_eq!(p.base_url, "http://localhost:8080/v1");
    assert!(p.is_loopback());
    assert_eq!(p.timeout, Duration::from_secs(3));
    assert_eq!(p.max_retries, 10);
    assert_eq!(p.max_response_bytes, 100);
    assert_eq!(p.ssl_bundle.as_deref(), Some("bundle-SECRET"));
    assert_eq!(p.max_batch_size, 2048);
    assert_eq!(p.dimensions, Some(256));
    let shown = format!("{p:?}");
    assert!(
        !shown.contains("SECRET") && !shown.contains("localhost"),
        "{shown}"
    );
    assert_eq!(embedding_of("max-batch-size = 1").max_batch_size, 1);
}

#[test]
fn chat_and_embeddings_live_side_by_side() {
    let settings = load(
        "[ai]\nkind = \"openai\"\nmodel = \"chat\"\n\
         [ai.embeddings]\nkind = \"openai\"\nmodel = \"vectors\"\n\
         [ai.providers.embeddings]\nkind = \"openai\"\nmodel = \"second\"",
    )
    .unwrap();
    let chat: Vec<_> = settings.providers.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(chat, ["default", "embeddings"]);
    assert_eq!(settings.embeddings.len(), 1);
    assert_eq!(settings.embeddings[0].model, "vectors");
}

#[test]
fn embeddings_inherit_nothing_from_ai() {
    let settings = load(
        "[ai]\nkind = \"openai\"\nmodel = \"chat\"\napi-key = \"sk-1\"\n\
         base-url = \"https://gateway.example/v1\"\ntimeout = \"1s\"\n\
         [ai.embeddings]\nkind = \"openai\"\nmodel = \"m\"",
    )
    .unwrap();
    let p = &settings.embeddings[0];
    assert!(p.api_key.is_none());
    assert_eq!(p.base_url, "https://api.openai.com/v1");
    assert_eq!(p.timeout, Duration::from_secs(120));
}

#[test]
fn named_embedding_providers() {
    let settings = load(
        "[ai.embeddings.providers.b]\nkind = \"openai\"\nmodel = \"m\"\n\
         [ai.embeddings.providers.a-1]\nkind = \"openai\"\nmodel = \"m\"",
    )
    .unwrap();
    let names: Vec<_> = settings
        .embeddings
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(names, ["a-1", "b"]);
    assert_eq!(
        settings.embeddings[0].config_prefix(),
        "ai.embeddings.providers.a-1"
    );
    let named =
        |name: &str| format!("[ai.embeddings.providers.{name}]\nkind = \"openai\"\nmodel = \"m\"");
    refused(&named("A"), "ai.embeddings.providers.A");
    refused(&named("default"), "ai.embeddings.providers.default");
    refused(
        "[ai.embeddings.providers.a.providers.b]\nkind = \"openai\"",
        "ai.embeddings.providers.a.providers",
    );
    refused(
        "[ai.providers.a.embeddings]\nkind = \"openai\"",
        "ai.providers.a.embeddings",
    );
}

#[test]
fn invalid_embedding_keys_are_named_without_values() {
    refused("[ai.embeddings]\nmodel = \"m\"", "ai.embeddings.kind");
    refused("[ai.embeddings]\nkind = \"openai\"", "ai.embeddings.model");
    refused(
        "[ai.embeddings]\nkind = \"anthropic\"\nmodel = \"m\"",
        "ai.embeddings.kind",
    );
    for (line, field) in [
        ("max-batch-size = 0", "max-batch-size"),
        ("max-batch-size = 2049", "max-batch-size"),
        ("dimensions = 0", "dimensions"),
        ("timeout = \"0s\"", "timeout"),
        ("max-retries = 11", "max-retries"),
        ("max-response-bytes = 0", "max-response-bytes"),
        ("ssl-bundle = \" \"", "ssl-bundle"),
        ("api-key = \"SECRET\\n\"", "api-key"),
        ("base-url = \"http://SECRET.example/v1\"", "base-url"),
        ("max-tokens = 5", "max-tokens"),
    ] {
        let toml = format!("[ai.embeddings]\nkind = \"openai\"\nmodel = \"m\"\n{line}");
        refused(&toml, &format!("ai.embeddings.{field}"));
        let error = load(&toml).unwrap_err();
        let text = format!("{error} {error:?}");
        assert!(!text.contains("SECRET"), "{line}: {text}");
    }
}
