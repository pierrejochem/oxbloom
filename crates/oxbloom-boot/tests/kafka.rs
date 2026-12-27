//! `KafkaAutoConfiguration`: the publisher, the listeners, the start-up check, the failure
//! reports, the shutdown and the health indicator, run in process. The tests without
//! `kafka_conformance_` in their name need no broker: they use a closed port.

#![cfg(feature = "kafka")]

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use oxbloom_boot::{
    AutoConfiguration, Banner, KafkaAutoConfiguration, OxbloomApplication,
    OxbloomApplicationBuilder, StartupPhase,
};
use oxbloom_config::{Config, ConfigError};
use oxbloom_messaging::kafka::{
    KafkaError, KafkaListeners, KafkaSettings, KafkaTemplate, ListenerContainer, TlsMaterial,
};
use oxbloom_messaging::kafka_listeners;
use oxbloom_test::{Captured, ContextRunner, FailureView};

/// The SASL password of these tests; no report or output may contain it.
const SECRET: &str = "s3cret-pw";

/// A port that was free a moment ago: connecting is refused at once.
fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// A cluster that is not there, with a password. Top-level `kafka` keys can follow.
fn closed() -> String {
    format!(
        "[kafka.sasl]\nmechanism = \"plain\"\nusername = \"app\"\npassword = \"{SECRET}\"\n\
         [kafka]\nbootstrap-servers = \"127.0.0.1:{}\"\ngroup-id = \"boot\"\n\
         connect-timeout = \"300ms\"\nshutdown-timeout = \"1s\"\n",
        closed_port()
    )
}

fn lazy() -> String {
    format!("{}connect-on-startup = false\n", closed())
}

struct Orders;

#[kafka_listeners]
impl Orders {
    #[kafka_listener(topic = "boot-orders")]
    async fn on_order(&self, _order: u32) -> Result<(), String> {
        Ok(())
    }
}

fn orders(builder: oxbloom_di::ContainerBuilder) -> oxbloom_di::ContainerBuilder {
    builder
        .instance(Orders)
        .provides(|o: Arc<Orders>| -> Arc<dyn KafkaListeners> { o })
}

fn application(toml: &str, output: Captured) -> OxbloomApplicationBuilder {
    OxbloomApplication::builder()
        .with_config(Config::from_str(toml).unwrap())
        .banner(Banner::off())
        .output(output)
        .auto_configuration::<KafkaAutoConfiguration>()
}

fn assert_no_secret(view: &FailureView<'_>) {
    let mut texts = vec![view.error().to_string(), format!("{:?}", view.error())];
    texts.extend(view.error().analysis().map(ToString::to_string));
    let mut cause = std::error::Error::source(view.error());
    while let Some(error) = cause {
        texts.push(error.to_string());
        texts.push(format!("{error:?}"));
        cause = error.source();
    }
    for text in texts {
        assert!(!text.contains(SECRET), "{text}");
    }
}

fn report(view: &FailureView<'_>) -> String {
    view.error().analysis().expect("a report").to_string()
}

#[test]
fn the_property_metadata_lists_every_key() {
    let keys: Vec<_> = KafkaAutoConfiguration::properties()
        .iter()
        .map(|p| p.key)
        .collect();
    let expected: Vec<_> = oxbloom_messaging::kafka::PROPERTIES
        .iter()
        .map(|p| p.0)
        .collect();
    assert_eq!(keys, expected);
}

#[tokio::test]
async fn no_kafka_section_registers_nothing() {
    ContextRunner::new()
        .auto_configuration::<KafkaAutoConfiguration>()
        .configure(orders)
        .run(|view| {
            assert!(!view.contains::<KafkaSettings>());
            assert!(!view.contains::<KafkaTemplate>());
            assert!(!view.contains::<ListenerContainer>());
        })
        .await;
}

#[tokio::test]
async fn connect_on_startup_false_boots_without_broker() {
    ContextRunner::new()
        .config_str(lazy())
        .auto_configuration::<KafkaAutoConfiguration>()
        .run(|view| {
            assert!(view.contains::<KafkaSettings>());
            assert!(view.contains::<KafkaTemplate>());
            // No `dyn KafkaListeners` bean: nothing consumes.
            assert!(!view.contains::<ListenerContainer>());
        })
        .await;
}

#[tokio::test]
async fn the_applications_own_template_wins() {
    ContextRunner::new()
        .config_str(lazy())
        .auto_configuration::<KafkaAutoConfiguration>()
        .configure(|b| {
            b.bean(|settings: Arc<KafkaSettings>| {
                KafkaTemplate::new((*settings).clone(), TlsMaterial::default())
            })
        })
        .run(|view| {
            // A second provider would make this ambiguous.
            assert!(view.get::<KafkaTemplate>().is_ok());
        })
        .await;
}

#[tokio::test]
async fn unreachable_cluster_fails_boot_naming_key_not_password() {
    // Without listeners, the check of the service fails.
    ContextRunner::new()
        .config_str(closed())
        .auto_configuration::<KafkaAutoConfiguration>()
        .run_failing(|view| {
            assert_eq!(view.error().phase(), StartupPhase::Service);
            assert_eq!(
                view.error().find_cause::<KafkaError>(),
                Some(&KafkaError::Connect)
            );
            let report = report(view);
            assert!(report.contains("`kafka.bootstrap-servers`"), "{report}");
            assert!(report.contains("not reachable"), "{report}");
            assert!(
                report.contains("`kafka.connect-on-startup = false`"),
                "{report}"
            );
            assert_no_secret(view);
        })
        .await;
}

#[tokio::test]
async fn unreachable_cluster_with_listeners_fails_in_the_declare_runner() {
    ContextRunner::new()
        .config_str(closed())
        .auto_configuration::<KafkaAutoConfiguration>()
        .configure(orders)
        .run_failing(|view| {
            assert_eq!(view.error().phase(), StartupPhase::Runner);
            assert_eq!(
                view.error().find_cause::<KafkaError>(),
                Some(&KafkaError::Connect)
            );
            let report = report(view);
            assert!(report.contains("`kafka.bootstrap-servers`"), "{report}");
            assert_no_secret(view);
        })
        .await;
}

#[tokio::test]
async fn listeners_without_a_group_id_name_the_key() {
    ContextRunner::new()
        .config_str(lazy().replace("group-id = \"boot\"\n", ""))
        .auto_configuration::<KafkaAutoConfiguration>()
        .configure(orders)
        .run_failing(|view| {
            assert_eq!(view.error().phase(), StartupPhase::Container);
            assert_eq!(
                view.error().find_cause::<KafkaError>(),
                Some(&KafkaError::NoGroup)
            );
            let report = report(view);
            assert!(report.contains("`kafka.group-id`"), "{report}");
            assert_no_secret(view);
        })
        .await;
}

struct Twice;

#[kafka_listeners]
impl Twice {
    #[kafka_listener(topic = "boot-orders")]
    async fn again(&self, _order: u32) -> Result<(), String> {
        Ok(())
    }
}

#[tokio::test]
async fn a_duplicate_topic_is_reported() {
    ContextRunner::new()
        .config_str(lazy())
        .auto_configuration::<KafkaAutoConfiguration>()
        .configure(orders)
        .configure(|b| {
            b.instance(Twice)
                .provides(|t: Arc<Twice>| -> Arc<dyn KafkaListeners> { t })
        })
        .run_failing(|view| {
            assert_eq!(
                view.error().find_cause::<KafkaError>(),
                Some(&KafkaError::DuplicateTopic)
            );
            let report = report(view);
            assert!(report.contains("same topic"), "{report}");
            assert_no_secret(view);
        })
        .await;
}

#[tokio::test]
async fn invalid_key_report() {
    for (extra, key) in [
        ("connect-timeout-ms = 5", "`kafka.connect-timeout-ms`"),
        ("publish-timeout = \"0s\"", "`kafka.publish-timeout`"),
        ("[kafka.retry]\nattempts = 0", "`kafka.retry.attempts`"),
    ] {
        ContextRunner::new()
            .config_str(format!("{}{extra}\n", lazy()))
            .auto_configuration::<KafkaAutoConfiguration>()
            .run_failing(move |view| {
                assert_eq!(view.error().phase(), StartupPhase::Container);
                assert!(view.error().find_cause::<ConfigError>().is_some());
                let report = report(view);
                assert!(report.contains(key), "{report}");
                assert_no_secret(view);
            })
            .await;
    }
}

#[tokio::test]
async fn unknown_ssl_bundle_names_key() {
    ContextRunner::new()
        .config_str(format!("{}tls = true\nssl-bundle = \"nope\"\n", lazy()))
        .auto_configuration::<KafkaAutoConfiguration>()
        .run_failing(|view| {
            let report = report(view);
            assert!(report.contains("`kafka.ssl-bundle`"), "{report}");
            // With the feature `ssl` the bundle is unknown; without it the feature is missing.
            let why = if cfg!(feature = "ssl") {
                "does not exist"
            } else {
                "`ssl` feature"
            };
            assert!(report.contains(why), "{report}");
            assert_no_secret(view);
        })
        .await;
}

/// With a bundle and `tls`, and without the check at start, the application boots.
#[cfg(feature = "ssl")]
#[tokio::test]
async fn a_bundle_with_tls_boots_without_broker() {
    let ca = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])
        .unwrap()
        .cert
        .pem();
    ContextRunner::new()
        .config_str(format!(
            "{}tls = true\nssl-bundle = \"mq\"\n[ssl.bundle.pem.mq]\ntrust = '''\n{ca}'''",
            lazy()
        ))
        .auto_configuration::<oxbloom_boot::SslAutoConfiguration>()
        .auto_configuration::<KafkaAutoConfiguration>()
        .configure(orders)
        .run(|view| {
            assert!(view.contains::<KafkaTemplate>());
            assert!(view.contains::<ListenerContainer>());
        })
        .await;
}

#[cfg(feature = "amqp")]
#[tokio::test]
async fn amqp_and_kafka_both_wire() {
    use oxbloom_messaging::amqp::RabbitTemplate;

    let toml = format!(
        "{}[amqp]\nurl = \"amqp://127.0.0.1:1\"\nconnect-on-startup = false\n",
        lazy()
    );
    ContextRunner::new()
        .config_str(toml)
        .auto_configuration::<oxbloom_boot::AmqpAutoConfiguration>()
        .auto_configuration::<KafkaAutoConfiguration>()
        .configure(orders)
        .run(|view| {
            assert!(view.contains::<RabbitTemplate>());
            assert!(view.contains::<KafkaTemplate>());
            assert!(view.contains::<ListenerContainer>());
        })
        .await;
}

/// Without the check at start an unreachable cluster is only logged, and the listeners keep the
/// application running until shutdown, which returns while the cluster stays away.
#[tokio::test]
async fn listeners_keep_the_application_running() {
    let output = Captured::new();
    let builder = application(&lazy(), output.clone()).configure(orders);
    let shutdown = builder.shutdown_handle();
    let run = builder.run();
    tokio::pin!(run);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut run)
            .await
            .is_err(),
        "the run ended by itself"
    );
    shutdown.trigger();
    let status = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("shutdown did not finish")
        .expect("the run failed");
    assert_eq!(status.code(), 0);
    assert!(!output.contains(SECRET), "{}", output.contents());
}

#[cfg(feature = "actuator")]
mod health {
    use std::sync::Mutex;
    use std::time::Instant;

    use oxbloom_actuator::{HealthIndicator, KafkaHealthIndicator, Status};
    use oxbloom_boot::{ActuatorAutoConfiguration, RunListener};
    use oxbloom_di::Container;
    use oxbloom_messaging::kafka::Listener;
    use oxbloom_test::TestKafka;
    use oxbloom_web::{Controller, Route};

    use super::*;

    /// The actuator joins only an application with a controller.
    struct Hello;
    impl Controller for Hello {
        fn routes(self: Arc<Self>) -> Vec<Route> {
            Vec::new()
        }
    }

    fn hello(builder: oxbloom_di::ContainerBuilder) -> oxbloom_di::ContainerBuilder {
        builder
            .instance(Hello)
            .provides(|c: Arc<Hello>| -> Arc<dyn Controller> { c })
    }

    #[tokio::test]
    async fn kafka_health_is_down_without_broker() {
        let found: Arc<Mutex<Option<Arc<dyn HealthIndicator>>>> = Arc::default();
        let keep = found.clone();
        ContextRunner::new()
            .config_str(lazy())
            .auto_configuration::<ActuatorAutoConfiguration>()
            .auto_configuration::<KafkaAutoConfiguration>()
            .configure(hello)
            .run(move |view| {
                *keep.lock().unwrap() = Some(view.get::<dyn HealthIndicator>().unwrap());
            })
            .await;
        let indicator = found.lock().unwrap().take().unwrap();
        assert_eq!(indicator.name(), "kafka");
        let health = indicator.health().await;
        assert_eq!(health.status, Status::Down);
        assert_eq!(health.details["error"], "connection failed");
    }

    fn live(kafka: &TestKafka) -> String {
        format!(
            "{}group-id = \"{}\"\n",
            kafka.config_snippet(),
            kafka.group()
        )
    }

    #[tokio::test]
    #[ignore = "needs a broker: set OXBLOOM_TEST_KAFKA_SERVERS (compose.test.yaml)"]
    async fn kafka_conformance_health_is_down_until_the_listeners_have_joined() {
        let kafka = TestKafka::from_env();
        let config = Config::from_str(&live(&kafka)).unwrap();
        let settings = KafkaSettings::from_config(&config).unwrap();
        let listener = Listener::new("never", kafka.topic("health"), |_| async { Ok(()) });
        let container =
            ListenerContainer::new(settings.clone(), TlsMaterial::default(), vec![listener])
                .unwrap();
        let template = Arc::new(KafkaTemplate::new(settings, TlsMaterial::default()));
        // The cluster answers, and the container was never started.
        template.check().await.unwrap();
        let indicator = KafkaHealthIndicator::new(template.clone(), Some(Arc::new(container)));
        let health = indicator.health().await;
        assert_eq!(health.status, Status::Down);
        assert_eq!(health.details["error"], "listeners not subscribed");
        template.close().await;
        kafka.close().await;
    }

    #[derive(Default)]
    struct Inbox(Mutex<Vec<u64>>);

    /// Written by hand: the attribute takes only a fixed topic, and this one is new in every run.
    struct Receiver {
        topic: String,
        inbox: Arc<Inbox>,
    }

    impl KafkaListeners for Receiver {
        fn kafka_listeners(self: Arc<Self>) -> Vec<Listener> {
            let inbox = self.inbox.clone();
            vec![Listener::new(
                "Receiver::on_number",
                self.topic.clone(),
                move |record| {
                    let inbox = inbox.clone();
                    async move {
                        let body = std::str::from_utf8(record.body()).ok();
                        let number: Option<u64> = body.and_then(|body| body.parse().ok());
                        inbox.0.lock().unwrap().extend(number);
                        Ok(())
                    }
                },
            )]
        }
    }

    type Beans = (Arc<KafkaTemplate>, Arc<dyn HealthIndicator>);

    #[derive(Clone, Default)]
    struct Ready(Arc<Mutex<Option<Beans>>>);
    impl RunListener for Ready {
        fn ready(&self, c: &Container) {
            let beans = (c.get().unwrap(), c.get::<dyn HealthIndicator>().unwrap());
            *self.0.lock().unwrap() = Some(beans);
        }
    }

    #[tokio::test]
    #[ignore = "needs a broker: set OXBLOOM_TEST_KAFKA_SERVERS (compose.test.yaml)"]
    async fn kafka_conformance_a_listener_bean_receives_a_record_and_health_is_up() {
        let kafka = TestKafka::from_env();
        let topic = kafka.topic("inbox");
        let number: u64 = 42;
        let inbox = Arc::new(Inbox::default());
        let receiver = Receiver {
            topic: topic.clone(),
            inbox: inbox.clone(),
        };
        let ready = Ready::default();
        let output = Captured::new();
        let builder = application(&live(&kafka), output)
            .auto_configuration::<ActuatorAutoConfiguration>()
            .listener(ready.clone())
            .configure(hello)
            .configure(move |b| {
                b.instance(receiver)
                    .provides(|r: Arc<Receiver>| -> Arc<dyn KafkaListeners> { r })
            });
        let shutdown = builder.shutdown_handle();
        let run = tokio::spawn(builder.run());

        let deadline = Instant::now() + Duration::from_secs(30);
        let wait = || async {
            assert!(Instant::now() < deadline, "not in time");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let (template, indicator) = loop {
            if let Some(beans) = ready.0.lock().unwrap().take() {
                break beans;
            }
            wait().await;
        };
        template.publish(&topic, &number).await.unwrap();
        while !inbox.0.lock().unwrap().contains(&number) {
            wait().await;
        }
        while indicator.health().await.status != Status::Up {
            wait().await;
        }

        shutdown.trigger();
        let status = tokio::time::timeout(Duration::from_secs(30), run)
            .await
            .expect("shutdown did not finish")
            .unwrap()
            .expect("the run failed");
        assert_eq!(status.code(), 0);
        kafka.close().await;
    }
}
