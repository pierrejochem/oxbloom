//! `TestRabbit`: queues of its own on a RabbitMQ broker for a test.

use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lapin::options::QueueDeleteOptions;
use lapin::types::ShortString;
use lapin::{Connection, ConnectionProperties};
use oxbloom_messaging::jobs::wait_queue_name;

use crate::names::{toml_basic_string, unique_suffix};

/// The environment variable with the URL of the broker.
const AMQP_ENV: &str = "OXBLOOM_TEST_AMQP_URL";

/// The limit of the whole of [`TestRabbit::close`].
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

/// Queue names for one test on the RabbitMQ broker whose URL is in `OXBLOOM_TEST_AMQP_URL`.
///
/// `make test-db` starts such a broker. Tests share it: each queue has a unique name, and
/// [`close`](TestRabbit::close) deletes only the queues that [`queue`](TestRabbit::queue) and
/// [`job_queue`](TestRabbit::job_queue) named, with their dead-letter and wait queues. The URL
/// can hold a password, so neither `Debug` nor any message of this type shows it.
///
/// Call `close` at the end of a test, after the listeners have stopped. There is no cleanup on
/// drop, so a test that panics before `close` leaves its queues on the broker. Exchanges are not
/// deleted.
///
/// `close` connects without TLS material of its own: for an `amqps://` URL, the certificate of
/// the broker must be trusted by the platform roots.
///
/// # Examples
///
/// ```no_run
/// // Needs a broker: run `make test-db` or set OXBLOOM_TEST_AMQP_URL.
/// use oxbloom_boot::AmqpAutoConfiguration;
/// use oxbloom_messaging::amqp::RabbitTemplate;
/// use oxbloom_test::{ContextRunner, TestRabbit};
///
/// # async fn run() {
/// let broker = TestRabbit::from_env();
/// ContextRunner::new()
///     .config_str(broker.config_snippet())
///     .auto_configuration::<AmqpAutoConfiguration>()
///     .run(|view| assert!(view.contains::<RabbitTemplate>()))
///     .await;
/// broker.close().await;
/// # }
/// ```
pub struct TestRabbit {
    url: String,
    queues: Mutex<Vec<String>>,
}

impl fmt::Debug for TestRabbit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestRabbit")
            .field("url", &"<redacted>")
            .field("queues", &*self.queues())
            .finish()
    }
}

/// Reads the broker URL variable; the panic names the variable and never the value.
fn server_url(var: &str) -> String {
    std::env::var(var).unwrap_or_else(|_| {
        panic!("the environment variable {var} is not set; run `make test-db` or set it to the URL of a RabbitMQ broker")
    })
}

impl TestRabbit {
    /// Takes the broker from `OXBLOOM_TEST_AMQP_URL`. It does not connect.
    ///
    /// # Panics
    ///
    /// Panics naming the variable when it is not set.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a broker: run `make test-db` or set OXBLOOM_TEST_AMQP_URL.
    /// # async fn run() {
    /// let broker = oxbloom_test::TestRabbit::from_env();
    /// broker.close().await;
    /// # }
    /// ```
    pub fn from_env() -> TestRabbit {
        TestRabbit::with_url(server_url(AMQP_ENV))
    }

    fn with_url(url: String) -> TestRabbit {
        TestRabbit {
            url,
            queues: Mutex::default(),
        }
    }

    fn queues(&self) -> MutexGuard<'_, Vec<String>> {
        // A push cannot leave the list half done.
        self.queues.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new queue name that ends in `name`, different at every call. It declares nothing;
    /// [`close`](TestRabbit::close) deletes the queue and `<queue>.dlq`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a broker: run `make test-db` or set OXBLOOM_TEST_AMQP_URL.
    /// let broker = oxbloom_test::TestRabbit::from_env();
    /// let queue = broker.queue("orders");
    /// assert!(queue.starts_with("oxbloom-test.") && queue.ends_with(".orders"));
    /// ```
    pub fn queue(&self, name: &str) -> String {
        let queue = format!("oxbloom-test.{}.{name}", unique_suffix());
        self.queues().push(queue.clone());
        queue
    }

    /// A new queue name as of [`queue`](TestRabbit::queue), for jobs that are retried after
    /// `delays`. It declares nothing; [`close`](TestRabbit::close) deletes the queue,
    /// `<queue>.dlq` and the wait queue of each delay, which
    /// [`wait_queue_name`](oxbloom_messaging::jobs::wait_queue_name) names.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a broker: run `make test-db` or set OXBLOOM_TEST_AMQP_URL.
    /// use std::time::Duration;
    ///
    /// let broker = oxbloom_test::TestRabbit::from_env();
    /// let queue = broker.job_queue("mail", &[Duration::from_secs(10)]);
    /// assert!(queue.ends_with(".mail"));
    /// ```
    pub fn job_queue(&self, name: &str, delays: &[Duration]) -> String {
        let queue = self.queue(name);
        self.queues()
            .extend(delays.iter().map(|delay| wait_queue_name(&queue, *delay)));
        queue
    }

    /// An `[amqp]` section for [`ContextRunner::config_str`](crate::ContextRunner::config_str)
    /// with the URL of the broker. Plain `amqp` keys and further tables can follow it. It holds
    /// the URL, so do not print it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a broker: run `make test-db` or set OXBLOOM_TEST_AMQP_URL.
    /// let broker = oxbloom_test::TestRabbit::from_env();
    /// let toml = format!("{}publish-timeout = \"1s\"\n", broker.config_snippet());
    /// assert!(toml.starts_with("[amqp]\nurl = \""));
    /// ```
    pub fn config_snippet(&self) -> String {
        format!("[amqp]\nurl = {}\n", toml_basic_string(&self.url))
    }

    /// Deletes every queue that [`queue`](TestRabbit::queue) and
    /// [`job_queue`](TestRabbit::job_queue) named, its `<queue>.dlq` and the wait queues of its
    /// delays, within ten seconds; one that does not exist is no failure. A failure is reported
    /// on stderr with a fixed text and the queue names, never with the URL.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a broker: run `make test-db` or set OXBLOOM_TEST_AMQP_URL.
    /// # async fn run() {
    /// let broker = oxbloom_test::TestRabbit::from_env();
    /// broker.close().await;
    /// # }
    /// ```
    pub async fn close(self) {
        let queues = std::mem::take(&mut *self.queues());
        if queues.is_empty() {
            return;
        }
        let deleted = tokio::time::timeout(CLOSE_TIMEOUT, delete_queues(&self.url, &queues)).await;
        if !matches!(deleted, Ok(Some(()))) {
            eprintln!("oxbloom-test: could not delete the RabbitMQ queues {queues:?}");
        }
    }
}

/// `None` for any failure: an error could quote parts of the URL.
async fn delete_queues(url: &str, queues: &[String]) -> Option<()> {
    let connection = Connection::connect(url, ConnectionProperties::default())
        .await
        .ok()?;
    let channel = connection.create_channel().await.ok()?;
    for queue in queues {
        for name in [queue.clone(), format!("{queue}.dlq")] {
            // `lapin` panics on a name longer than 255 bytes, which no queue has.
            let Ok(name) = ShortString::try_new(name) else {
                continue;
            };
            channel
                .queue_delete(name, QueueDeleteOptions::default())
                .await
                .ok()?;
        }
    }
    connection.close(200, "OK".into()).await.ok()
}

#[cfg(test)]
mod tests {
    use lapin::options::QueueDeclareOptions;
    use lapin::types::FieldTable;
    use lapin::{Connection, ConnectionProperties};
    use oxbloom_config::Config;
    use oxbloom_messaging::amqp::AmqpSettings;

    use super::*;

    const URL: &str = "amqp://app:hunter2@127.0.0.1:1/vhost";

    #[test]
    fn debug_hides_url() {
        let broker = TestRabbit::with_url(URL.to_owned());
        let queue = broker.queue("orders");
        let text = format!("{broker:?}");
        assert!(
            !text.contains("hunter2") && !text.contains("127.0.0.1"),
            "{text}"
        );
        assert!(text.contains(&queue), "{text}");
    }

    #[test]
    fn queue_names_are_unique() {
        let (a, b) = (
            TestRabbit::with_url(URL.to_owned()),
            TestRabbit::with_url(URL.to_owned()),
        );
        let names = [a.queue("orders"), a.queue("orders"), b.queue("orders")];
        assert_ne!(names[0], names[1]);
        assert_ne!(names[0], names[2]);
        assert_ne!(names[1], names[2]);
        for name in &names {
            assert!(
                name.starts_with("oxbloom-test.") && name.ends_with(".orders"),
                "{name}"
            );
        }
    }

    #[test]
    fn the_snippet_gives_the_url() {
        let broker = TestRabbit::with_url(URL.to_owned());
        let toml = format!("{}connect-on-startup = false\n", broker.config_snippet());
        let settings = AmqpSettings::from_config(&Config::from_str(&toml).unwrap()).unwrap();
        assert_eq!(settings.url.expose(), URL);
        assert!(!settings.connect_on_startup);
    }

    #[test]
    fn a_missing_variable_panics_with_its_name() {
        let var = format!("OXBLOOM_TEST_UNSET_{}", unique_suffix());
        let payload = std::panic::catch_unwind(|| server_url(&var)).expect_err("a panic");
        let text = payload.downcast_ref::<String>().expect("a text payload");
        assert!(text.contains(&var), "{text}");
    }

    #[tokio::test]
    async fn an_unreachable_broker_does_not_fail_close() {
        let broker = TestRabbit::with_url(URL.to_owned());
        broker.queue("orders");
        broker.close().await;
    }

    /// Whether the queue is there. The broker closes the channel of a failed passive
    /// declaration, so each question has a channel of its own.
    async fn exists(connection: &Connection, queue: &str) -> bool {
        let options = QueueDeclareOptions {
            passive: true,
            ..QueueDeclareOptions::default()
        };
        let channel = connection.create_channel().await.expect("a channel");
        channel
            .queue_declare(queue.into(), options, FieldTable::default())
            .await
            .is_ok()
    }

    #[tokio::test]
    #[ignore = "needs a broker: set OXBLOOM_TEST_AMQP_URL (compose.test.yaml)"]
    async fn amqp_conformance_test_rabbit_cleans_up() {
        let broker = TestRabbit::from_env();
        let url = broker.url.clone();
        let queues = [broker.queue("orders"), broker.queue("audit")];
        let jobs = broker.job_queue("mail", &[Duration::from_secs(10)]);
        // What a listener declares: the queue and its dead-letter queue. For jobs there is a
        // wait queue as well.
        let mut names: Vec<String> = queues
            .iter()
            .chain([&jobs])
            .flat_map(|queue| [queue.clone(), format!("{queue}.dlq")])
            .collect();
        names.push(format!("{jobs}.retry.10000"));
        let connection = Connection::connect(&url, ConnectionProperties::default())
            .await
            .expect("the broker");
        let channel = connection.create_channel().await.expect("a channel");
        let options = QueueDeclareOptions {
            durable: true,
            ..QueueDeclareOptions::default()
        };
        for name in &names {
            channel
                .queue_declare(name.as_str().into(), options, FieldTable::default())
                .await
                .expect("declare");
            assert!(exists(&connection, name).await, "{name}");
        }

        broker.close().await;

        for name in &names {
            assert!(!exists(&connection, name).await, "{name} is still there");
        }
        connection.close(200, "OK".into()).await.expect("close");
    }
}
