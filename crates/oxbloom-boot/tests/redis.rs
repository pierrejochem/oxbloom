//! `RedisAutoConfiguration`: the `RedisConnection` bean, the start-up check, the failure reports,
//! the health indicator and the Redis session store, run in process. No test needs a Redis
//! server: they use a closed port, or a fake server that speaks just enough RESP.

#![cfg(feature = "redis")]

use std::net::TcpListener;
#[cfg(any(feature = "actuator", feature = "session-redis"))]
use std::sync::Arc;

use oxbloom_boot::{AutoConfiguration, RedisAutoConfiguration, StartupPhase};
use oxbloom_config::{Config, ConfigError};
use oxbloom_redis::{RedisClient, RedisConnection, RedisError, RedisSettings};
use oxbloom_test::{ContextRunner, FailureView};

/// A port that was free a moment ago: connecting is refused at once.
fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// A `redis` table for a closed port that does not connect while the application starts.
fn lazy() -> String {
    format!(
        "[redis]\nurl = \"redis://127.0.0.1:{}\"\nconnect-on-startup = false\n",
        closed_port()
    )
}

/// A fake server that knows `PING` and has no keys.
fn fake_server() -> u16 {
    use std::io::{BufRead, BufReader, Write};

    /// The name of the next command, or `None` when the peer is gone.
    fn command(reader: &mut impl BufRead) -> Option<String> {
        let mut line = || {
            let mut line = String::new();
            (reader.read_line(&mut line).ok()? > 0).then(|| line.trim_end().to_string())
        };
        let parts: usize = line()?.strip_prefix('*')?.parse().ok()?;
        let mut name = None;
        for _ in 0..parts {
            line()?;
            let part = line()?;
            name.get_or_insert(part);
        }
        name
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            std::thread::spawn(move || {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                while let Some(name) = command(&mut reader) {
                    let reply = match name.as_str() {
                        "PING" => "+PONG\r\n",
                        "GET" => "$-1\r\n",
                        _ => "+OK\r\n",
                    };
                    if stream.write_all(reply.as_bytes()).is_err() {
                        break;
                    }
                }
            });
        }
    });
    port
}

/// A connection the application builds itself.
fn own_connection(port: u16) -> RedisConnection {
    let config = Config::from_str(&format!("[redis]\nurl = \"redis://127.0.0.1:{port}\"")).unwrap();
    let settings = RedisSettings::from_config(&config).unwrap();
    RedisClient::build(&settings, None).unwrap().connection()
}

/// Every text of a failed run that must never contain a secret.
fn failure_texts(view: &FailureView<'_>) -> Vec<String> {
    vec![
        view.error().to_string(),
        format!("{:?}", view.error()),
        view.error()
            .analysis()
            .map(ToString::to_string)
            .unwrap_or_default(),
        view.output().contents(),
    ]
}

#[test]
fn the_property_metadata_lists_every_key() {
    let keys: Vec<_> = RedisAutoConfiguration::properties()
        .iter()
        .map(|p| p.key)
        .collect();
    let expected: Vec<_> = oxbloom_redis::PROPERTIES.iter().map(|p| p.0).collect();
    assert_eq!(keys, expected);
}

#[tokio::test]
async fn no_redis_table_registers_nothing() {
    ContextRunner::new()
        .auto_configuration::<RedisAutoConfiguration>()
        .run(|view| {
            assert!(!view.contains::<RedisSettings>());
            assert!(!view.contains::<RedisClient>());
            assert!(!view.contains::<RedisConnection>());
        })
        .await;
}

#[tokio::test]
async fn beans_are_registered() {
    ContextRunner::new()
        .config_str(lazy())
        .auto_configuration::<RedisAutoConfiguration>()
        .run(|view| {
            assert!(view.contains::<RedisSettings>());
            assert!(view.contains::<RedisClient>());
            assert!(view.contains::<RedisConnection>());
        })
        .await;
}

#[tokio::test]
async fn a_reachable_server_starts() {
    ContextRunner::new()
        .config_str(format!(
            "[redis]\nurl = \"redis://127.0.0.1:{}\"",
            fake_server()
        ))
        .auto_configuration::<RedisAutoConfiguration>()
        .run(|view| assert!(view.contains::<RedisConnection>()))
        .await;
}

/// `redis.url` names a closed port, so the start-up check passes only on the application's
/// connection.
#[tokio::test]
async fn application_connection_bean_wins() {
    let port = fake_server();
    ContextRunner::new()
        .config_str(format!(
            "[redis]\nurl = \"redis://127.0.0.1:{}\"",
            closed_port()
        ))
        .auto_configuration::<RedisAutoConfiguration>()
        .configure(move |b| b.bean(move || own_connection(port)))
        .run(|view| {
            // A second provider would make this ambiguous.
            assert!(view.get::<RedisConnection>().is_ok());
        })
        .await;
}

#[tokio::test]
async fn unreachable_server_fails_with_report_naming_redis_url() {
    ContextRunner::new()
        .config_str(format!(
            "[redis]\nurl = \"redis://127.0.0.1:{}\"",
            closed_port()
        ))
        .auto_configuration::<RedisAutoConfiguration>()
        .run_failing(|view| {
            assert_eq!(view.error().phase(), StartupPhase::Service);
            assert_eq!(
                view.error().find_cause::<RedisError>(),
                Some(&RedisError::Unreachable)
            );
            let report = view.error().analysis().expect("a report").to_string();
            assert!(report.contains("`redis.url`"), "{report}");
            assert!(report.contains("not reachable"), "{report}");
            assert!(
                report.contains("`redis.connect-on-startup = false`"),
                "{report}"
            );
        })
        .await;
}

/// The check is limited by `connect-timeout` and not by the shorter `command-timeout`, and the
/// report says that the server was silent.
#[tokio::test]
async fn a_silent_server_fails_after_the_connect_timeout() {
    use std::time::{Duration, Instant};

    // Never accepted: the kernel completes the handshake and nothing answers.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let start = Instant::now();
    ContextRunner::new()
        .config_str(format!(
            "[redis]\nurl = \"redis://127.0.0.1:{port}\"\nconnect-timeout = \"600ms\"\n\
             command-timeout = \"100ms\""
        ))
        .auto_configuration::<RedisAutoConfiguration>()
        .run_failing(|view| {
            assert_eq!(
                view.error().find_cause::<RedisError>(),
                Some(&RedisError::TimedOut)
            );
            let report = view.error().analysis().expect("a report").to_string();
            assert!(report.contains("`redis.connect-timeout`"), "{report}");
        })
        .await;
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(600), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}

#[tokio::test]
async fn report_and_output_hide_the_password() {
    let port = closed_port();
    // An unreachable server, a URL the client refuses, and a URL of the wrong type.
    for url in [
        format!("\"redis://leaky-user:hunter2@127.0.0.1:{port}/0\""),
        "\"http://leaky-user:hunter2@secret-host/0\"".to_string(),
        "\"rediss://leaky-user:hunter2@secret-host/0#insecure\"".to_string(),
        "[\"redis://leaky-user:hunter2@secret-host/0\"]".to_string(),
    ] {
        ContextRunner::new()
            .config_str(format!("[redis]\nurl = {url}"))
            .auto_configuration::<RedisAutoConfiguration>()
            .run_failing(|view| {
                let report = view.error().analysis().expect("a report").to_string();
                assert!(report.contains("`redis.url`"), "{report}");
                for text in failure_texts(view) {
                    for secret in ["hunter2", "leaky-user", "secret-host", "127.0.0.1"] {
                        assert!(!text.contains(secret), "{secret}: {text}");
                    }
                }
            })
            .await;
    }
}

#[tokio::test]
async fn an_unknown_key_is_named() {
    ContextRunner::new()
        .config_str("[redis]\nurl = \"redis://cache\"\npool-size = 3")
        .auto_configuration::<RedisAutoConfiguration>()
        .run_failing(|view| {
            assert_eq!(view.error().phase(), StartupPhase::Container);
            let report = view.error().analysis().expect("a report").to_string();
            assert!(report.contains("`redis.pool-size`"), "{report}");
        })
        .await;
}

#[cfg(feature = "ssl")]
mod ssl {
    use super::*;
    use oxbloom_boot::SslAutoConfiguration;

    fn bundle() -> String {
        let ca = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .unwrap()
            .cert
            .pem();
        format!("[ssl.bundle.pem.cache]\ntrust = '''\n{ca}'''\n")
    }

    #[tokio::test]
    async fn unknown_bundle_names_redis_ssl_bundle() {
        ContextRunner::new()
            .config_str(format!(
                "{}[redis]\nurl = \"rediss://secret-host\"\nssl-bundle = \"nope\"",
                bundle()
            ))
            // Listed first on purpose: the bundles must still be there.
            .auto_configuration::<RedisAutoConfiguration>()
            .auto_configuration::<SslAutoConfiguration>()
            .run_failing(|view| {
                assert_eq!(view.error().phase(), StartupPhase::Container);
                let config = view.error().find_cause::<ConfigError>().unwrap();
                assert!(
                    matches!(config, ConfigError::Invalid { key, .. } if key == "redis.ssl-bundle"),
                    "{config:?}"
                );
                let report = view.error().analysis().expect("a report").to_string();
                assert!(report.contains("`redis.ssl-bundle`"), "{report}");
                assert!(report.contains("available bundles: cache"), "{report}");
                for text in failure_texts(view) {
                    assert!(!text.contains("secret-host"), "{text}");
                }
            })
            .await;
    }

    #[tokio::test]
    async fn a_known_bundle_is_used() {
        ContextRunner::new()
            .config_str(format!(
                "{}[redis]\nurl = \"rediss://localhost\"\nssl-bundle = \"cache\"\n\
                 connect-on-startup = false",
                bundle()
            ))
            .auto_configuration::<RedisAutoConfiguration>()
            .auto_configuration::<SslAutoConfiguration>()
            .run(|view| assert!(view.contains::<RedisConnection>()))
            .await;
    }

    #[tokio::test]
    async fn a_bundle_without_tls_names_both_keys() {
        ContextRunner::new()
            .config_str(format!(
                "{}[redis]\nurl = \"redis://secret-host\"\nssl-bundle = \"cache\"",
                bundle()
            ))
            .auto_configuration::<RedisAutoConfiguration>()
            .auto_configuration::<SslAutoConfiguration>()
            .run_failing(|view| {
                let report = view.error().analysis().expect("a report").to_string();
                assert!(report.contains("`redis.ssl-bundle`"), "{report}");
                assert!(report.contains("`redis.url`"), "{report}");
            })
            .await;
    }
}

#[cfg(feature = "actuator")]
mod health {
    use super::*;
    use oxbloom_boot::ActuatorAutoConfiguration;
    use oxbloom_test::{RunningApp, TestApp};
    use oxbloom_web::{Controller, HttpMethod, Route};
    use serde_json::{Value, json};

    struct Hello;
    impl Controller for Hello {
        fn routes(self: Arc<Self>) -> Vec<Route> {
            vec![Route::new(HttpMethod::Get, "/hello", |_| async { "hello" })]
        }
    }

    fn app(redis: &str) -> TestApp {
        TestApp::web()
            .config_str(format!(
                "[management.health]\nshow-details = \"always\"\n\
                 [management.health.readiness]\ninclude = [\"redis\"]\n{redis}"
            ))
            // Listed first on purpose: the connection must still be there.
            .auto_configuration::<ActuatorAutoConfiguration>()
            .auto_configuration::<RedisAutoConfiguration>()
            .configure(|b| {
                b.instance(Hello)
                    .provides(|c: Arc<Hello>| -> Arc<dyn Controller> { c })
            })
    }

    async fn health(app: &RunningApp) -> (u16, String) {
        let res = app.client().get("/actuator/health").send().await;
        (res.status().as_u16(), res.text())
    }

    #[tokio::test]
    async fn health_is_down_with_fixed_text() {
        let app = app(&lazy()).start().await;
        let (status, text) = health(&app).await;
        assert_eq!(status, 503, "{text}");
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            body["components"]["redis"],
            json!({"status": "DOWN", "details": {"error": "connection failed"}}),
            "{body}"
        );
        app.stop().await;
    }

    /// The indicator checks the application's connection, not the one of `redis.url`.
    #[tokio::test]
    async fn health_is_up_on_the_application_connection() {
        let port = fake_server();
        let app = app(&lazy())
            .configure(move |b| b.bean(move || own_connection(port)))
            .start()
            .await;
        let (status, text) = health(&app).await;
        assert_eq!(status, 200, "{text}");
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["components"]["redis"]["status"], "UP", "{body}");
        app.stop().await;
    }
}

#[cfg(feature = "session-redis")]
mod session {
    use super::*;
    use oxbloom_boot::{SessionAutoConfiguration, auto_configurations};
    use oxbloom_core::SystemClock;
    use oxbloom_redis::RedisSessionStore;
    use oxbloom_security::{
        Argon2PasswordEncoder, DelegatingPasswordEncoder, InMemorySessionStore, PasswordEncoder,
        SessionFilter, SessionSettings, SessionStore,
    };

    const SECRET: &str = "an-example-secret-of-32-bytes!!!";

    /// The session group is listed first on purpose: the store must still be there.
    fn runner(session: &str) -> ContextRunner {
        ContextRunner::new()
            .config_str(format!("{}[security.session]\n{session}", lazy()))
            .auto_configuration::<SessionAutoConfiguration>()
            .auto_configuration::<RedisAutoConfiguration>()
    }

    /// Whether the filter runs on the in-memory store, the only one with a per-user index.
    fn filter_is_in_memory(view: &oxbloom_test::ContextView<'_>) -> bool {
        let filter = view.get::<SessionFilter>().unwrap();
        filter.principal_sessions().is_some()
    }

    #[tokio::test]
    async fn store_bean_is_redis_when_store_is_memory() {
        for session in ["", "store = \"memory\""] {
            runner(session)
                .run(|view| {
                    assert!(view.contains::<RedisSessionStore>());
                    assert!(view.contains::<dyn SessionStore>());
                    assert!(!filter_is_in_memory(view));
                })
                .await;
        }
    }

    #[tokio::test]
    async fn application_store_wins() {
        runner("")
            .configure(|b| {
                b.bean(|| {
                    InMemorySessionStore::new(&SessionSettings::default(), Arc::new(SystemClock))
                })
                .provides(|s: Arc<InMemorySessionStore>| -> Arc<dyn SessionStore> { s })
            })
            .run(|view| {
                assert!(!view.contains::<RedisSessionStore>());
                assert!(filter_is_in_memory(view));
            })
            .await;
    }

    #[tokio::test]
    async fn cookie_store_ignores_it() {
        runner(&format!("store = \"cookie\"\nsecret = \"{SECRET}\""))
            .run(|view| {
                assert!(!view.contains::<RedisSessionStore>());
                assert!(view.contains::<SessionFilter>());
                assert!(view.contains::<RedisConnection>());
            })
            .await;
    }

    /// The store runs on the application's connection: the fake server answers, while the
    /// closed port of `redis.url` would give an error.
    #[tokio::test]
    async fn the_store_uses_the_connection_bean() {
        use oxbloom_boot::{ApplicationArguments, ApplicationRunner, RunnerError, async_trait};

        struct Load(Arc<dyn SessionStore>);

        #[async_trait]
        impl ApplicationRunner for Load {
            async fn run(&self, _: &ApplicationArguments) -> Result<(), RunnerError> {
                let found = self.0.load("an-id").await.map_err(RunnerError::new)?;
                assert!(found.is_none());
                Ok(())
            }
        }

        let port = fake_server();
        runner("")
            .configure(move |b| {
                b.bean(move || own_connection(port))
                    .bean(|store: Arc<dyn SessionStore>| Load(store))
                    .provides(|l: Arc<Load>| -> Arc<dyn ApplicationRunner> { l })
            })
            .run(|_| {})
            .await;
    }

    #[tokio::test]
    async fn max_sessions_per_user_fails_startup() {
        let encoder = Argon2PasswordEncoder::new(8, 1, 1).unwrap();
        let password = DelegatingPasswordEncoder::argon2(encoder).encode("wonderland");
        ContextRunner::new()
            .config_str(format!(
                "{}[security.form-login]\nenabled = true\n\
                 [security.session]\nmax-sessions-per-user = 2\n\
                 [security.users.alice]\npassword = \"{password}\"\nroles = [\"USER\"]\n",
                lazy()
            ))
            .auto_configurations(auto_configurations())
            .run_failing(|view| {
                assert_eq!(view.error().phase(), StartupPhase::Container);
                let report = view.error().analysis().expect("a report").to_string();
                assert!(
                    report.contains(
                        "`security.session.max-sessions-per-user` is set, but the session store \
                         cannot list the sessions of a user"
                    ),
                    "{report}"
                );
                // `store = "memory"` is already in effect here, so the advice names Redis.
                assert!(report.contains("Redis"), "{report}");
            })
            .await;
    }
}
