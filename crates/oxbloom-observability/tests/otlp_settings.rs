//! Tests for `OtlpSettings` and the `otlp` field of `TracingSettings`.

use std::time::Duration;

use oxbloom_config::{Config, ConfigError};
use oxbloom_observability::{OtlpSettings, TracingSettings};

const SECTION: &str = "[management.tracing.otlp]\n";

fn config(toml: &str) -> Config {
    Config::from_str(toml).unwrap()
}

fn read(toml: &str) -> Result<OtlpSettings, ConfigError> {
    OtlpSettings::from_config(&config(toml))
}

fn error_of(toml: &str) -> String {
    read(toml).expect_err(toml).to_string()
}

fn with(lines: &str) -> String {
    format!("{SECTION}{lines}")
}

fn enabled(lines: &str) -> String {
    format!("{SECTION}enabled = true\nendpoint = \"https://c.test\"\n{lines}")
}

#[test]
fn defaults_are_off_with_the_documented_values() {
    for settings in [
        OtlpSettings::default(),
        read("").unwrap(),
        read(SECTION).unwrap(),
    ] {
        assert!(!settings.enabled);
        assert_eq!(settings.endpoint, None);
        assert!(settings.headers.is_empty());
        assert_eq!(settings.timeout, Duration::from_secs(10));
        assert_eq!(settings.batch_size, 512);
        assert_eq!(settings.max_queue_size, 2048);
        assert_eq!(settings.flush_interval, Duration::from_secs(5));
        assert_eq!(settings.service_name, "oxbloom");
    }
}

#[test]
fn every_key_is_read() {
    let settings = read(&with(
        "enabled = true\nendpoint = \"https://c.test:4318/otlp/\"\ntimeout = \"3s\"\n\
         batch-size = 10\nmax-queue-size = 20\nflush-interval = \"250ms\"\n\
         service-name = \"shop\"\n[management.tracing.otlp.headers]\nAuthorization = \"Bearer x\"\n\
         x-team = \"a b\"",
    ))
    .unwrap();
    assert!(settings.enabled);
    assert_eq!(
        settings.endpoint.as_deref(),
        Some("https://c.test:4318/otlp/")
    );
    assert_eq!(settings.timeout, Duration::from_secs(3));
    assert_eq!(settings.batch_size, 10);
    assert_eq!(settings.max_queue_size, 20);
    assert_eq!(settings.flush_interval, Duration::from_millis(250));
    assert_eq!(settings.service_name, "shop");
    let headers: Vec<(&str, &str)> = settings
        .headers
        .iter()
        .map(|(n, v)| (n.as_str(), v.expose().as_str()))
        .collect();
    assert_eq!(headers, [("authorization", "Bearer x"), ("x-team", "a b")]);
}

#[test]
fn tracing_settings_carries_the_otlp_section() {
    assert_eq!(TracingSettings::default().otlp, OtlpSettings::default());
    let settings = TracingSettings::from_config(&config(&with("service-name = \"shop\""))).unwrap();
    assert_eq!(settings.otlp.service_name, "shop");
    assert!(settings.enabled && settings.trust_incoming);
    assert_eq!(TracingSettings::PROPERTIES.len(), 2);
}

#[test]
fn service_name_defaults_to_application_name() {
    let name = |toml: &str| read(toml).unwrap().service_name;
    assert_eq!(name("[application]\nname = \"shop\""), "shop");
    let long = "a".repeat(200);
    assert_eq!(
        name(&format!("[application]\nname = \"{long}\"")),
        "a".repeat(128)
    );
    // 127 ASCII bytes and a 2-byte character: the cut goes before the character.
    let wide = format!("{}é", "a".repeat(127));
    assert_eq!(
        name(&format!("[application]\nname = \"{wide}\"")),
        "a".repeat(127)
    );
    assert_eq!(name("[application]\nname = \"\""), "oxbloom");
    assert_eq!(
        name(&format!(
            "[application]\nname = \"shop\"\n{}",
            with("service-name = \"own\"")
        )),
        "own"
    );
}

#[test]
fn endpoint_is_required_only_when_enabled() {
    assert!(read(&with("enabled = false")).is_ok());
    let text = error_of(&with("enabled = true"));
    assert!(text.contains("management.tracing.otlp.endpoint"), "{text}");
    assert!(
        read(&with(
            "enabled = true\nendpoint = \"http://localhost:4318\""
        ))
        .is_ok()
    );
}

#[test]
fn endpoint_rules() {
    for bad in [
        "ftp://c.test",
        "c.test:4318",
        "/v1",
        "http://",
        "https://c.test/#x",
        "https://c.test/v1/traces",
        "https://c.test/v1/traces/",
        "",
    ] {
        let text = error_of(&with(&format!("endpoint = \"{bad}\"")));
        assert!(
            text.contains("management.tracing.otlp.endpoint"),
            "{bad}: {text}"
        );
    }
    for good in ["http://localhost:4318", "https://c.test/otlp/"] {
        let settings = read(&with(&format!("endpoint = \"{good}\""))).unwrap();
        assert_eq!(settings.endpoint.as_deref(), Some(good));
    }
}

#[test]
fn endpoint_with_userinfo_is_refused_without_echo() {
    let text = error_of(&with("endpoint = \"https://user:hunter2@c.test\""));
    assert!(text.contains("management.tracing.otlp.endpoint"), "{text}");
    assert!(
        !text.contains("hunter2") && !text.contains("c.test"),
        "{text}"
    );
}

#[test]
fn endpoint_with_query_is_refused_without_echo() {
    let text = error_of(&with("endpoint = \"https://c.test/?token=hunter2\""));
    assert!(text.contains("management.tracing.otlp.endpoint"), "{text}");
    assert!(
        !text.contains("hunter2") && !text.contains("c.test"),
        "{text}"
    );
}

fn headers_toml(entries: &[(&str, &str)]) -> String {
    let mut toml = format!("{SECTION}[management.tracing.otlp.headers]\n");
    for (name, value) in entries {
        toml.push_str(&format!("\"{name}\" = \"{value}\"\n"));
    }
    toml
}

#[test]
fn header_rules() {
    let mut refused: Vec<(String, String)> = Vec::new();
    for name in [
        "content-type",
        "Content-Length",
        "HOST",
        "transfer-encoding",
        "Connection",
        "te",
        "Upgrade",
        "TraceParent",
        "bad name",
        "",
    ] {
        refused.push((name.to_string(), "ok".to_string()));
    }
    refused.push(("n".repeat(65), "ok".to_string()));
    for value in [
        "a\\u0001b".to_string(),
        " zq9lead".to_string(),
        "zq9trail\\t".to_string(),
        "caf\u{e9}".to_string(),
        "v".repeat(1025),
    ] {
        refused.push(("x-ok".to_string(), value));
    }
    for (name, value) in &refused {
        let toml = headers_toml(&[(name, value)]);
        let text = read(&toml).expect_err(&toml).to_string();
        assert!(
            text.contains("management.tracing.otlp.headers"),
            "{name:?}: {text}"
        );
        if name.len() > 1 {
            assert!(!text.contains(name.as_str()), "{text} echoes the name");
        }
        if value.len() > 3 && value != "ok" {
            assert!(!text.contains(value.as_str()), "{text} echoes the value");
        }
    }
    // Two spellings of one name never reach the settings: `Config` refuses them.
    let toml = headers_toml(&[("Authorization", "a"), ("authorization", "b")]);
    assert!(Config::from_str(&toml).is_err());

    let long_name = "n".repeat(64);
    let long_value = "v".repeat(1024);
    let settings = read(&headers_toml(&[
        (&long_name, &long_value),
        ("X-Empty", ""),
        ("b-inner", "a b\\tc"),
        ("A-First", "1"),
    ]))
    .unwrap();
    let names: Vec<&str> = settings.headers.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["a-first", "b-inner", long_name.as_str(), "x-empty"]);
    assert_eq!(settings.headers[1].1.expose(), "a b\tc");
    assert_eq!(settings.headers[3].1.expose(), "");
}

#[test]
fn settings_limits_are_enforced() {
    let refused = [
        ("timeout", "\"0ms\"", "timeout"),
        ("timeout", "\"61s\"", "timeout"),
        ("batch-size", "0", "batch-size"),
        ("batch-size", "4097", "batch-size"),
        ("max-queue-size", "0", "max-queue-size"),
        ("max-queue-size", "16385", "max-queue-size"),
        ("flush-interval", "\"99ms\"", "flush-interval"),
        ("flush-interval", "\"61s\"", "flush-interval"),
        ("service-name", "\"\"", "service-name"),
    ];
    for (key, value, name) in refused {
        let text = error_of(&with(&format!("{key} = {value}")));
        assert!(
            text.contains(&format!("management.tracing.otlp.{name}")),
            "{key}: {text}"
        );
    }
    let long = "s".repeat(129);
    let text = error_of(&with(&format!("service-name = \"{long}\"")));
    assert!(
        text.contains("management.tracing.otlp.service-name"),
        "{text}"
    );
    assert!(!text.contains(&long), "{text}");
    let text = error_of(&with("batch-size = 600\nmax-queue-size = 500"));
    assert!(
        text.contains("management.tracing.otlp.batch-size"),
        "{text}"
    );

    let mut many = with("");
    many.push_str("[management.tracing.otlp.headers]\n");
    for i in 0..17 {
        many.push_str(&format!("h{i} = \"v\"\n"));
    }
    let text = error_of(&many);
    assert!(text.contains("management.tracing.otlp.headers"), "{text}");
    let sixteen = many.replace("h16 = \"v\"\n", "");
    assert_eq!(read(&sixteen).unwrap().headers.len(), 16);

    let long = "s".repeat(128);
    let ok = read(&with(&format!(
        "timeout = \"1ms\"\nbatch-size = 1\nflush-interval = \"100ms\"\nservice-name = \"{long}\""
    )))
    .unwrap();
    assert_eq!((ok.timeout, ok.batch_size), (Duration::from_millis(1), 1));
    let ok = read(&with(
        "timeout = \"60s\"\nbatch-size = 4096\nmax-queue-size = 16384\nflush-interval = \"60s\"",
    ))
    .unwrap();
    assert_eq!((ok.batch_size, ok.max_queue_size), (4096, 16384));
    assert_eq!(ok.flush_interval, Duration::from_secs(60));
    assert!(read(&with("batch-size = 500\nmax-queue-size = 500")).is_ok());
}

#[test]
fn a_small_queue_lowers_the_default_batch_size() {
    let settings = read(&with("max-queue-size = 100")).unwrap();
    assert_eq!(settings.batch_size, 100);
    assert_eq!(
        read(&with("max-queue-size = 9000")).unwrap().batch_size,
        512
    );
}

#[test]
fn unknown_key_is_named_with_the_valid_keys() {
    let text = error_of(&with("endpont = \"https://c.test\""));
    assert!(text.contains("management.tracing.otlp"), "{text}");
    assert!(text.contains("endpont"), "{text}");
    assert!(
        text.contains("expected") && text.contains("endpoint"),
        "{text}"
    );
}

#[test]
fn wrong_type_names_the_key_only() {
    for (toml, key) in [
        (with("timeout = true"), "management.tracing.otlp.timeout"),
        (
            "[management.tracing.otlp]\nheaders = 5".to_string(),
            "management.tracing.otlp.headers",
        ),
        (
            "[management.tracing.otlp.headers]\nsecret-name = 5".to_string(),
            "management.tracing.otlp.headers",
        ),
        (
            "[management.tracing]\notlp = 1".to_string(),
            "management.tracing.otlp",
        ),
        (
            with("batch-size = \"secret-value-42\""),
            "management.tracing.otlp.batch-size",
        ),
    ] {
        let text = error_of(&toml);
        assert!(text.contains(key), "{toml}: {text}");
        assert!(
            !text.contains("secret-name") && !text.contains("secret-value-42"),
            "{text}"
        );
    }
}

#[test]
fn limits_and_types_are_checked_when_disabled() {
    assert!(read(&with("enabled = false\ntimeout = \"0ms\"")).is_err());
    assert!(read(&with("enabled = false\nendpoint = \"ftp://c.test\"")).is_err());
    assert!(read(&with("enabled = false\nbatch-size = \"x\"")).is_err());
}

#[test]
fn keys_from_the_environment_are_read() {
    let vars = [
        ("OXBLOOM_MANAGEMENT__TRACING__OTLP__ENABLED", "true"),
        (
            "OXBLOOM_MANAGEMENT__TRACING__OTLP__ENDPOINT",
            "https://c.test",
        ),
        (
            "OXBLOOM_MANAGEMENT__TRACING__OTLP__HEADERS__AUTHORIZATION",
            "Bearer env-secret",
        ),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()));
    let config = Config::builder()
        .dir("does-not-exist")
        .env_prefix("OXBLOOM")
        .env_from(vars)
        .build()
        .unwrap();
    let settings = OtlpSettings::from_config(&config).unwrap();
    assert!(settings.enabled);
    assert_eq!(settings.endpoint.as_deref(), Some("https://c.test"));
    assert_eq!(settings.headers[0].0, "authorization");
    assert_eq!(settings.headers[0].1.expose(), "Bearer env-secret");
    let debug = format!("{settings:?}");
    assert!(!debug.contains("env-secret"), "{debug}");
    let debug = format!("{:?}", TracingSettings::from_config(&config).unwrap());
    assert!(!debug.contains("env-secret"), "{debug}");
}

#[test]
fn debug_shows_the_header_count_only() {
    let settings = read(&enabled(
        "[management.tracing.otlp.headers]\nx-api-key = \"hunter2\"\nx-other = \"v\"",
    ))
    .unwrap();
    let debug = format!("{settings:?}");
    assert!(debug.contains("headers: 2"), "{debug}");
    for leaked in ["hunter2", "x-api-key", "x-other", "c.test"] {
        assert!(!debug.contains(leaked), "{debug} shows {leaked}");
    }
}

#[test]
fn partial_eq_compares_header_values() {
    let one = |value: &str| read(&headers_toml(&[("x-key", value)])).unwrap();
    assert_eq!(one("a"), one("a"));
    assert_ne!(one("a"), one("b"));
    assert_ne!(one("a"), OtlpSettings::default());
}

#[test]
fn properties_list_the_eight_keys() {
    let rows: Vec<(&str, &str, &str)> = OtlpSettings::PROPERTIES
        .iter()
        .map(|p| (p.0, p.1, p.2))
        .collect();
    assert_eq!(
        rows,
        [
            ("management.tracing.otlp.enabled", "boolean", "false"),
            ("management.tracing.otlp.endpoint", "String", ""),
            (
                "management.tracing.otlp.headers",
                "table of String to String",
                ""
            ),
            ("management.tracing.otlp.timeout", "Duration", "10s"),
            ("management.tracing.otlp.batch-size", "usize", "512"),
            ("management.tracing.otlp.max-queue-size", "usize", "2048"),
            ("management.tracing.otlp.flush-interval", "Duration", "5s"),
            (
                "management.tracing.otlp.service-name",
                "String",
                "application.name or oxbloom"
            ),
        ]
    );
    for (_, _, _, description) in OtlpSettings::PROPERTIES {
        assert!(description.ends_with('.'), "{description}");
    }
}
