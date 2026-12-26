//! `AmqpAutoConfiguration`: the publisher, the listeners, the start-up check, the failure
//! reports, the shutdown and the health indicator, run in process. The tests without
//! `amqp_conformance_` in their name need no broker: they use a closed port.

#![cfg(feature = "amqp")]

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use oxbloom_boot::{
    AmqpAutoConfiguration, AutoConfiguration, Banner, OxbloomApplication,
    OxbloomApplicationBuilder, StartupPhase,
};
use oxbloom_config::{Config, ConfigError};
use oxbloom_messaging::amqp::{
    AmqpError, AmqpListeners, AmqpSettings, ListenerContainer, RabbitTemplate, TlsMaterial,
};
use oxbloom_messaging::amqp_listeners;
use oxbloom_messaging::jobs::Jobs;
use oxbloom_test::{Captured, ContextRunner, FailureView};

/// The password of every URL of these tests; no report or output may contain it.
const SECRET: &str = "s3cret-pw";

/// A port that was free a moment ago: connecting is refused at once.
fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn closed() -> String {
    format!(
        "[amqp]\nurl = \"amqp://app:{SECRET}@127.0.0.1:{}\"\n",
        closed_port()
    )
}

fn lazy() -> String {
    format!("{}connect-on-startup = false\n", closed())
}

struct Orders;

#[amqp_listeners]
impl Orders {
    #[amqp_listener(queue = "boot-orders")]
    async fn on_order(&self, _order: u32) -> Result<(), String> {
        Ok(())
    }
}

fn orders(builder: oxbloom_di::ContainerBuilder) -> oxbloom_di::ContainerBuilder {
    builder
        .instance(Orders)
        .provides(|o: Arc<Orders>| -> Arc<dyn AmqpListeners> { o })
}

fn application(toml: &str, output: Captured) -> OxbloomApplicationBuilder {
    OxbloomApplication::builder()
        .with_config(Config::from_str(toml).unwrap())
        .banner(Banner::off())
        .output(output)
        .auto_configuration::<AmqpAutoConfiguration>()
}

/// Every text of a failed run, which must never contain the URL or the password.
fn assert_no_secret(view: &FailureView<'_>) {
    let texts = [
        view.error().to_string(),
        format!("{:?}", view.error()),
        view.error()
            .analysis()
            .map(ToString::to_string)
            .unwrap_or_default(),
        view.output().contents(),
    ];
    for text in texts {
        assert!(!text.contains(SECRET), "{text}");
        assert!(!text.contains("amqp://app"), "{text}");
        assert!(!text.contains("127.0.0.1"), "{text}");
    }
}

fn report(view: &FailureView<'_>) -> String {
    view.error().analysis().expect("a report").to_string()
}

#[test]
fn the_property_metadata_lists_every_key() {
    let keys: Vec<_> = AmqpAutoConfiguration::properties()
        .iter()
        .map(|p| p.key)
        .collect();
    let expected: Vec<_> = oxbloom_messaging::amqp::PROPERTIES
        .iter()
        .map(|p| p.0)
        .collect();
    assert_eq!(keys, expected);
}

#[tokio::test]
async fn no_amqp_section_registers_nothing() {
    ContextRunner::new()
        .auto_configuration::<AmqpAutoConfiguration>()
        .configure(orders)
        .run(|view| {
            assert!(!view.contains::<AmqpSettings>());
            assert!(!view.contains::<RabbitTemplate>());
            assert!(!view.contains::<ListenerContainer>());
        })
        .await;
}

#[tokio::test]
async fn connect_on_startup_false_boots_without_broker() {
    ContextRunner::new()
        .config_str(lazy())
        .auto_configuration::<AmqpAutoConfiguration>()
        .run(|view| {
            assert!(view.contains::<AmqpSettings>());
            assert!(view.contains::<RabbitTemplate>());
            // No `dyn AmqpListeners` bean: nothing consumes.
            assert!(!view.contains::<ListenerContainer>());
        })
        .await;
}

#[tokio::test]
async fn the_applications_own_template_wins() {
    ContextRunner::new()
        .config_str(lazy())
        .auto_configuration::<AmqpAutoConfiguration>()
        .configure(|b| {
            b.bean(|settings: Arc<AmqpSettings>| {
                RabbitTemplate::new((*settings).clone(), TlsMaterial::default())
            })
        })
        .run(|view| {
            // A second provider would make this ambiguous.
            assert!(view.get::<RabbitTemplate>().is_ok());
        })
        .await;
}

#[tokio::test]
async fn jobs_bean_exists_with_an_amqp_section() {
    ContextRunner::new()
        .config_str(lazy())
        .auto_configuration::<AmqpAutoConfiguration>()
        .run(|view| assert!(view.get::<Jobs>().is_ok()))
        .await;
}

#[tokio::test]
async fn the_applications_own_jobs_win() {
    ContextRunner::new()
        .config_str(lazy())
        .auto_configuration::<AmqpAutoConfiguration>()
        .configure(|b| {
            b.bean(
                |template: Arc<RabbitTemplate>, settings: Arc<AmqpSettings>| {
                    Jobs::new(template, (*settings).clone(), TlsMaterial::default())
                },
            )
        })
        .run(|view| {
            // A second provider would make this ambiguous.
            assert!(view.get::<Jobs>().is_ok());
        })
        .await;
}

#[tokio::test]
async fn unreachable_broker_fails_boot_naming_key_not_url() {
    // Without listeners, the check of the service fails.
    ContextRunner::new()
        .config_str(closed())
        .auto_configuration::<AmqpAutoConfiguration>()
        .run_failing(|view| {
            assert_eq!(view.error().phase(), StartupPhase::Service);
            assert_eq!(
                view.error().find_cause::<AmqpError>(),
                Some(&AmqpError::Connect)
            );
            let report = report(view);
            assert!(report.contains("`amqp.url`"), "{report}");
            assert!(report.contains("not reachable"), "{report}");
            assert!(
                report.contains("`amqp.connect-on-startup = false`"),
                "{report}"
            );
            assert_no_secret(view);
        })
        .await;
}

#[tokio::test]
async fn unreachable_broker_with_listeners_fails_in_the_declare_runner() {
    ContextRunner::new()
        .config_str(closed())
        .auto_configuration::<AmqpAutoConfiguration>()
        .configure(orders)
        .run_failing(|view| {
            assert_eq!(view.error().phase(), StartupPhase::Runner);
            assert_eq!(
                view.error().find_cause::<AmqpError>(),
                Some(&AmqpError::Connect)
            );
            let report = report(view);
            assert!(report.contains("`amqp.url`"), "{report}");
            assert_no_secret(view);
        })
        .await;
}

#[tokio::test]
async fn without_declare_an_unreachable_broker_still_fails_boot_with_listeners() {
    ContextRunner::new()
        .config_str(format!("{}declare = false\n", closed()))
        .auto_configuration::<AmqpAutoConfiguration>()
        .configure(orders)
        .run_failing(|view| {
            assert!(report(view).contains("`amqp.url`"));
            assert_no_secret(view);
        })
        .await;
}

#[tokio::test]
async fn an_unusable_url_names_the_key_only() {
    ContextRunner::new()
        .config_str(format!("[amqp]\nurl = \"http://app:{SECRET}@127.0.0.1\""))
        .auto_configuration::<AmqpAutoConfiguration>()
        .run_failing(|view| {
            let report = report(view);
            assert!(report.contains("`amqp.url`"), "{report}");
            assert!(!report.contains("not reachable"), "{report}");
            assert_no_secret(view);
        })
        .await;
}

/// A value that can never work fails the startup also without the check at start.
#[tokio::test]
async fn an_unusable_url_fails_boot_without_the_check_at_start() {
    ContextRunner::new()
        .config_str(format!(
            "[amqp]\nurl = \"http://app:{SECRET}@127.0.0.1\"\nconnect-on-startup = false"
        ))
        .auto_configuration::<AmqpAutoConfiguration>()
        .configure(orders)
        .run_failing(|view| {
            assert_eq!(view.error().phase(), StartupPhase::Container);
            assert_eq!(
                view.error().find_cause::<AmqpError>(),
                Some(&AmqpError::InvalidUrl)
            );
            let report = report(view);
            assert!(report.contains("`amqp.url`"), "{report}");
            assert!(!report.contains("#[amqp_listener]"), "{report}");
            assert_no_secret(view);
        })
        .await;
}

#[cfg(feature = "ssl")]
#[tokio::test]
async fn a_bundle_with_a_plain_url_fails_boot_without_the_check_at_start() {
    let ca = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])
        .unwrap()
        .cert
        .pem();
    ContextRunner::new()
        .config_str(format!(
            "{}ssl-bundle = \"mq\"\n[ssl.bundle.pem.mq]\ntrust = '''\n{ca}'''",
            lazy()
        ))
        .auto_configuration::<oxbloom_boot::SslAutoConfiguration>()
        .auto_configuration::<AmqpAutoConfiguration>()
        .configure(orders)
        .run_failing(|view| {
            assert_eq!(view.error().phase(), StartupPhase::Container);
            assert_eq!(
                view.error().find_cause::<AmqpError>(),
                Some(&AmqpError::BundleWithoutTls)
            );
            let report = report(view);
            assert!(report.contains("`amqps://`"), "{report}");
            assert!(report.contains("`amqp.ssl-bundle`"), "{report}");
            assert_no_secret(view);
        })
        .await;
}

/// `amqps://` with a bundle that can connect: without the check at start the application boots.
#[cfg(feature = "ssl")]
#[tokio::test]
async fn a_bundle_with_a_tls_url_boots_without_broker() {
    let ca = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])
        .unwrap()
        .cert
        .pem();
    let toml = lazy().replace("amqp://", "amqps://");
    ContextRunner::new()
        .config_str(format!(
            "{toml}ssl-bundle = \"mq\"\n[ssl.bundle.pem.mq]\ntrust = '''\n{ca}'''"
        ))
        .auto_configuration::<oxbloom_boot::SslAutoConfiguration>()
        .auto_configuration::<AmqpAutoConfiguration>()
        .configure(orders)
        .run(|view| {
            assert!(view.contains::<AmqpSettings>());
            assert!(view.contains::<RabbitTemplate>());
            assert!(view.contains::<ListenerContainer>());
        })
        .await;
}

#[tokio::test]
async fn invalid_key_report() {
    for (extra, key) in [
        ("prefetch = 0", "`amqp.prefetch`"),
        ("connect-timeout = \"0s\"", "`amqp.connect-timeout`"),
        ("hearbeat = \"5s\"", "`amqp.hearbeat`"),
    ] {
        ContextRunner::new()
            .config_str(format!("{}{extra}\n", lazy()))
            .auto_configuration::<AmqpAutoConfiguration>()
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
        .config_str(format!("{}ssl-bundle = \"nope\"\n", lazy()))
        .auto_configuration::<AmqpAutoConfiguration>()
        .run_failing(|view| {
            let report = report(view);
            assert!(report.contains("`amqp.ssl-bundle`"), "{report}");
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

struct Twice;

#[amqp_listeners]
impl Twice {
    #[amqp_listener(queue = "boot-orders")]
    async fn again(&self, _order: u32) -> Result<(), String> {
        Ok(())
    }
}

#[tokio::test]
async fn a_duplicate_queue_is_reported() {
    ContextRunner::new()
        .config_str(lazy())
        .auto_configuration::<AmqpAutoConfiguration>()
        .configure(orders)
        .configure(|b| {
            b.instance(Twice)
                .provides(|t: Arc<Twice>| -> Arc<dyn AmqpListeners> { t })
        })
        .run_failing(|view| {
            assert_eq!(
                view.error().find_cause::<AmqpError>(),
                Some(&AmqpError::DuplicateQueue)
            );
            let report = report(view);
            assert!(report.contains("same queue"), "{report}");
            assert_no_secret(view);
        })
        .await;
}

/// Without the check at start an unreachable broker is only logged, and the listeners keep the
/// application running until shutdown, which returns while the broker stays away.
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

    use oxbloom_actuator::{HealthIndicator, Status};
    use oxbloom_boot::ActuatorAutoConfiguration;
    use oxbloom_web::{Controller, Route};

    use super::*;

    /// The actuator joins only an application with a controller.
    pub(super) struct Hello;
    impl Controller for Hello {
        fn routes(self: Arc<Self>) -> Vec<Route> {
            Vec::new()
        }
    }

    pub(super) fn hello(builder: oxbloom_di::ContainerBuilder) -> oxbloom_di::ContainerBuilder {
        builder
            .instance(Hello)
            .provides(|c: Arc<Hello>| -> Arc<dyn Controller> { c })
    }

    #[tokio::test]
    async fn rabbit_health_is_down_without_broker() {
        let found: Arc<Mutex<Option<Arc<dyn HealthIndicator>>>> = Arc::default();
        let keep = found.clone();
        ContextRunner::new()
            .config_str(lazy())
            .auto_configuration::<ActuatorAutoConfiguration>()
            .auto_configuration::<AmqpAutoConfiguration>()
            .configure(hello)
            .run(move |view| {
                *keep.lock().unwrap() = Some(view.get::<dyn HealthIndicator>().unwrap());
            })
            .await;
        let indicator = found.lock().unwrap().take().unwrap();
        assert_eq!(indicator.name(), "rabbit");
        let health = indicator.health().await;
        assert_eq!(health.status, Status::Down);
        assert_eq!(health.details["error"], "connection failed");
    }
}

/// These need a broker: `OXBLOOM_TEST_AMQP_URL`, see `make test-db`. They leave their uniquely
/// named queues on the test broker, which is thrown away: a `lapin` dev-dependency to delete
/// them would change the features of the whole boot test build.
mod conformance {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use oxbloom_boot::{ApplicationArguments, ApplicationRunner, RunListener, RunnerError};
    use oxbloom_di::Container;
    use oxbloom_messaging::amqp::Listener;
    use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

    use super::*;

    fn broker_url() -> String {
        std::env::var("OXBLOOM_TEST_AMQP_URL").expect("OXBLOOM_TEST_AMQP_URL")
    }

    fn broker_toml(url: &str) -> String {
        format!("[amqp]\nurl = \"{url}\"\n")
    }

    fn unique(name: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!("oxbloom-boot-{name}-{}-{nanos}", std::process::id())
    }

    /// The one listener of an application, on a queue that the test names.
    struct Source {
        queue: String,
        received: UnboundedSender<Vec<u8>>,
        /// Whether the handler never ends.
        hangs: bool,
        /// Set when a hanging handler is dropped.
        dropped: Arc<AtomicBool>,
    }

    struct SetOnDrop(Arc<AtomicBool>);
    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    impl AmqpListeners for Source {
        fn amqp_listeners(self: Arc<Self>) -> Vec<Listener> {
            let source = self.clone();
            vec![Listener::new("source", &self.queue, move |delivery| {
                let source = source.clone();
                async move {
                    let _guard = source.hangs.then(|| SetOnDrop(source.dropped.clone()));
                    let _ = source.received.send(delivery.body().to_vec());
                    if source.hangs {
                        std::future::pending::<()>().await;
                    }
                    Ok(())
                }
            })]
        }
    }

    fn source(
        queue: &str,
        hangs: bool,
        dropped: Arc<AtomicBool>,
    ) -> (
        impl FnOnce(oxbloom_di::ContainerBuilder) -> oxbloom_di::ContainerBuilder + use<>,
        tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    ) {
        let (sender, receiver) = unbounded_channel();
        let source = Source {
            queue: queue.to_owned(),
            received: sender,
            hangs,
            dropped,
        };
        let register = |b: oxbloom_di::ContainerBuilder| {
            b.instance(source)
                .provides(|s: Arc<Source>| -> Arc<dyn AmqpListeners> { s })
        };
        (register, receiver)
    }

    /// Publishes as an application runner does on a first deployment.
    struct Seed {
        template: Arc<RabbitTemplate>,
        queue: String,
    }

    #[oxbloom_boot::async_trait]
    impl ApplicationRunner for Seed {
        async fn run(&self, _args: &ApplicationArguments) -> Result<(), RunnerError> {
            self.template
                .publish(&self.queue, &7)
                .await
                .map_err(RunnerError::new)
        }
    }

    fn seed(
        queue: String,
    ) -> impl FnOnce(oxbloom_di::ContainerBuilder) -> oxbloom_di::ContainerBuilder {
        |b| {
            b.bean(move |template: Arc<RabbitTemplate>| Seed {
                template,
                queue: queue.clone(),
            })
            .provides(|s: Arc<Seed>| -> Arc<dyn ApplicationRunner> { s })
        }
    }

    /// Takes the template out of the container, and the health indicator with `actuator`.
    #[derive(Clone, Default)]
    struct Beans {
        template: Arc<Mutex<Option<Arc<RabbitTemplate>>>>,
        #[cfg(feature = "actuator")]
        health: Arc<Mutex<Option<Arc<dyn oxbloom_actuator::HealthIndicator>>>>,
    }

    impl RunListener for Beans {
        fn ready(&self, container: &Container) {
            *self.template.lock().unwrap() = container.get::<RabbitTemplate>().ok();
            #[cfg(feature = "actuator")]
            {
                *self.health.lock().unwrap() = container
                    .get::<dyn oxbloom_actuator::HealthIndicator>()
                    .ok();
            }
        }
    }

    /// A job type with a queue of its own in every run.
    #[cfg(feature = "metrics")]
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Counted;

    #[cfg(feature = "metrics")]
    impl oxbloom_messaging::jobs::Job for Counted {
        fn queue() -> String {
            static QUEUE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
            QUEUE.get_or_init(|| unique("counted")).clone()
        }
    }

    #[cfg(feature = "metrics")]
    struct Counting;

    #[cfg(feature = "metrics")]
    #[oxbloom_messaging::job_handlers]
    impl Counting {
        #[job_handler]
        async fn run(&self, _job: Counted) -> Result<(), String> {
            Ok(())
        }
    }

    /// Enqueues with the `Jobs` bean.
    #[cfg(feature = "metrics")]
    struct Enqueue(Arc<Jobs>);

    #[cfg(feature = "metrics")]
    #[oxbloom_boot::async_trait]
    impl ApplicationRunner for Enqueue {
        async fn run(&self, _args: &ApplicationArguments) -> Result<(), RunnerError> {
            self.0.enqueue(&Counted).await.map_err(RunnerError::new)
        }
    }

    #[cfg(feature = "metrics")]
    #[derive(Clone, Default)]
    struct Registry(Arc<Mutex<Option<Arc<oxbloom_observability::MeterRegistry>>>>);

    #[cfg(feature = "metrics")]
    impl RunListener for Registry {
        fn context_ready(&self, container: &Container) {
            *self.0.lock().unwrap() = container.get().ok();
        }
    }

    #[cfg(feature = "metrics")]
    #[tokio::test]
    #[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
    async fn amqp_conformance_boot_counts_jobs_in_the_applications_registry() {
        use oxbloom_messaging::jobs::Job as _;

        let registry = Registry::default();
        let builder = application(&broker_toml(&broker_url()), Captured::new())
            .auto_configuration::<oxbloom_boot::MetricsAutoConfiguration>()
            .listener(registry.clone())
            .configure(|b| {
                b.instance(Counting)
                    .provides(|c: Arc<Counting>| -> Arc<dyn AmqpListeners> { c })
                    .bean(|jobs: Arc<Jobs>| Enqueue(jobs))
                    .provides(|e: Arc<Enqueue>| -> Arc<dyn ApplicationRunner> { e })
            });
        let shutdown = builder.shutdown_handle();
        let drive = async {
            let queue = Counted::queue();
            let tags = oxbloom_observability::Tags::of([
                ("queue", queue.as_str()),
                ("outcome", "success"),
            ]);
            let counted = async {
                loop {
                    let found = registry.0.lock().unwrap().clone();
                    if let Some(registry) = found
                        && registry
                            .counter("oxbloom.jobs", tags.clone())
                            .unwrap()
                            .count()
                            == 1
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(10), counted)
                .await
                .expect("the job was not counted");
            shutdown.trigger();
        };
        let (result, ()) = tokio::join!(builder.run(), drive);
        result.expect("the run failed");
    }

    #[tokio::test]
    #[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
    async fn amqp_conformance_runner_publishes_on_first_start() {
        let queue = unique("first");
        let (listeners, mut received) = source(&queue, false, Arc::default());
        let output = Captured::new();
        let beans = Beans::default();
        let builder = application(&broker_toml(&broker_url()), output.clone())
            .listener(beans.clone())
            .configure(listeners)
            .configure(seed(queue.clone()));
        #[cfg(feature = "actuator")]
        let builder = builder
            .auto_configuration::<oxbloom_boot::ActuatorAutoConfiguration>()
            .configure(super::health::hello);
        let shutdown = builder.shutdown_handle();
        let drive = async {
            let body = tokio::time::timeout(Duration::from_secs(10), received.recv())
                .await
                .expect("nothing arrived");
            assert_eq!(body.as_deref(), Some(b"7".as_slice()));
            #[cfg(feature = "actuator")]
            {
                // The message can arrive before `ready`.
                let indicator = loop {
                    if let Some(indicator) = beans.health.lock().unwrap().clone() {
                        break indicator;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                };
                let health = indicator.health().await;
                assert_eq!(health.status, oxbloom_actuator::Status::Up);
            }
            shutdown.trigger();
        };
        let (status, ()) = tokio::time::timeout(Duration::from_secs(30), async {
            tokio::join!(builder.run(), drive)
        })
        .await
        .expect("the run did not end");
        assert_eq!(status.expect("the run failed").code(), 0);
    }

    /// Copies connections to the broker and counts those that the client ended.
    async fn counting_proxy() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::AtomicUsize;

        let url = broker_url();
        let start = url.find('@').map_or("amqp://".len(), |at| at + 1);
        let end = url[start..].find('/').map_or(url.len(), |at| start + at);
        let target = url[start..end].to_owned();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let proxied = format!("{}{address}{}", &url[..start], &url[end..]);
        let ended = Arc::new(AtomicUsize::new(0));
        let count = ended.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let server = tokio::net::TcpStream::connect(&target).await.unwrap();
                let count = count.clone();
                tokio::spawn(async move {
                    let (mut from_client, mut to_client) = client.into_split();
                    let (mut from_server, mut to_server) = server.into_split();
                    tokio::spawn(async move {
                        let _ = tokio::io::copy(&mut from_server, &mut to_client).await;
                    });
                    let _ = tokio::io::copy(&mut from_client, &mut to_server).await;
                    count.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        (proxied, ended)
    }

    /// The application keeps the template alive, so its connection ends during the run only
    /// when shutdown closes it.
    #[tokio::test]
    #[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
    async fn amqp_conformance_shutdown_closes_the_publisher() {
        let (url, ended) = counting_proxy().await;
        let beans = Beans::default();
        let builder = application(&broker_toml(&url), Captured::new()).listener(beans.clone());
        // No listeners and no runners: the run ends by itself, after the check at start.
        let status = tokio::time::timeout(Duration::from_secs(10), builder.run())
            .await
            .expect("the run did not end")
            .expect("the run failed");
        assert_eq!(status.code(), 0);
        assert!(beans.template.lock().unwrap().is_some());
        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            while ended.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        closed.await.expect("the connection was not closed");
    }

    #[tokio::test]
    #[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
    async fn amqp_conformance_refused_declaration_fails_boot_naming_declare() {
        // The broker refuses the declaration of a reserved name, as it refuses a queue that
        // exists with other arguments; the client cannot tell the two apart.
        let queue = format!("amq.{}", unique("refused"));
        let (listeners, _received) = source(&queue, false, Arc::default());
        ContextRunner::new()
            .config_str(broker_toml(&broker_url()))
            .auto_configuration::<AmqpAutoConfiguration>()
            .configure(listeners)
            .run_failing(|view| {
                assert_eq!(view.error().phase(), StartupPhase::Runner);
                assert_eq!(
                    view.error().find_cause::<AmqpError>(),
                    Some(&AmqpError::Declaration)
                );
                let report = report(view);
                assert!(report.contains("`amqp.declare`"), "{report}");
                assert!(report.contains("may"), "{report}");
                assert!(report.contains("connection was lost"), "{report}");
            })
            .await;
    }

    #[tokio::test]
    #[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
    async fn amqp_conformance_missing_queue_without_declare_names_declare() {
        let (listeners, _received) = source(&unique("absent"), false, Arc::default());
        ContextRunner::new()
            .config_str(format!("{}declare = false\n", broker_toml(&broker_url())))
            .auto_configuration::<AmqpAutoConfiguration>()
            .configure(listeners)
            .run_failing(|view| {
                assert_eq!(view.error().phase(), StartupPhase::Service);
                let report = report(view);
                assert!(report.contains("`amqp.declare`"), "{report}");
            })
            .await;
    }

    /// Boot's shutdown deadline is shorter than `amqp.shutdown-timeout`: boot abandons the
    /// stop of the listeners, and their handler is aborted with it.
    #[tokio::test]
    #[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
    async fn amqp_conformance_boot_deadline_aborts_running_handlers() {
        let queue = unique("deadline");
        let dropped: Arc<AtomicBool> = Arc::default();
        let (listeners, mut received) = source(&queue, true, dropped.clone());
        let output = Captured::new();
        let builder = application(&broker_toml(&broker_url()), output.clone())
            .shutdown_timeout(Duration::from_millis(500))
            .configure(listeners)
            .configure(seed(queue.clone()));
        let shutdown = builder.shutdown_handle();
        let drive = async {
            tokio::time::timeout(Duration::from_secs(10), received.recv())
                .await
                .expect("nothing arrived");
            shutdown.trigger();
        };
        let (status, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(builder.run(), drive)
        })
        .await
        .expect("shutdown waited for the handler");
        assert_eq!(status.expect("the run failed").code(), 0);
        assert!(
            output.contains("service AmqpListeners did not stop in time"),
            "{}",
            output.contents()
        );
        // The services of lower phases are not stopped after the deadline.
        assert!(
            output.contains("service Amqp did not stop in time"),
            "{}",
            output.contents()
        );
        tokio::time::timeout(Duration::from_secs(2), async {
            while !dropped.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the handler was not aborted");
    }
}

/// The listeners and the scheduler share the highest phase and order. The listeners come last
/// at start, so they stop first, also when the actuator moves this auto-configuration forward.
#[cfg(all(feature = "actuator", feature = "tasks"))]
#[tokio::test]
async fn the_listeners_start_after_every_other_service() {
    use std::sync::Mutex;

    use oxbloom_boot::{RunListener, Service, auto_configurations};
    use oxbloom_di::Container;
    use oxbloom_tasks::{Scheduling, scheduling};

    struct Reports;

    #[scheduling]
    impl Reports {
        #[scheduled(fixed_rate = "1h", name = "boot-amqp-refresh")]
        async fn refresh(&self) {}
    }

    /// The service names in start order.
    #[derive(Clone, Default)]
    struct Names(Arc<Mutex<Vec<&'static str>>>);
    impl RunListener for Names {
        fn context_ready(&self, container: &Container) {
            let mut services = container.get_all::<dyn Service>().unwrap();
            services.sort_by_key(|s| s.phase());
            *self.0.lock().unwrap() = services.iter().map(|s| s.name()).collect();
        }
    }

    let names = Names::default();
    let builder = OxbloomApplication::builder()
        .with_config(Config::from_str(&lazy()).unwrap())
        .banner(Banner::off())
        .output(std::io::sink())
        .listener(names.clone())
        .auto_configurations(auto_configurations())
        .exclude::<oxbloom_boot::WebServerAutoConfiguration>()
        .configure(orders)
        .configure(health::hello)
        .configure(|b| {
            b.instance(Reports)
                .provides(|r: Arc<Reports>| -> Arc<dyn Scheduling> { r })
        });
    builder.shutdown_handle().trigger();
    tokio::time::timeout(Duration::from_secs(10), builder.run())
        .await
        .expect("the run did not end")
        .expect("the run failed");
    let names = names.0.lock().unwrap();
    assert!(names.contains(&"TaskScheduler"), "{names:?}");
    assert_eq!(names.last(), Some(&"AmqpListeners"), "{names:?}");
}
