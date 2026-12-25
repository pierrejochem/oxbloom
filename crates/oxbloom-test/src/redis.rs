//! `TestRedis`: a key prefix of its own on a Redis server for a test.

use std::fmt;

use oxbloom_config::Config;
use oxbloom_redis::{RedisClient, RedisSettings, redis};

use crate::names::{toml_basic_string, unique_suffix};

/// The environment variable with the URL of the Redis server.
const REDIS_ENV: &str = "OXBLOOM_TEST_REDIS_URL";

/// How many keys the server looks at per `SCAN`.
const SCAN_COUNT: usize = 1000;

/// A key prefix for one test on the Redis server whose URL is in `OXBLOOM_TEST_REDIS_URL`.
///
/// `make test-db` starts such a server. Tests share it: each value has a unique prefix, and
/// [`close`](TestRedis::close) deletes only the keys below it. The URL can hold a password, so
/// neither `Debug` nor any message of this type shows it.
///
/// Call `close` at the end of a test. There is no cleanup on drop, so a test that panics before
/// `close` leaves its keys on the server; sessions expire there by themselves.
///
/// `close` connects without TLS material of its own: for a `rediss://` URL, the certificate of
/// the server must be trusted by the platform roots.
///
/// # Examples
///
/// ```no_run
/// // Needs a server: run `make test-db` or set OXBLOOM_TEST_REDIS_URL.
/// use oxbloom_boot::RedisAutoConfiguration;
/// use oxbloom_redis::RedisConnection;
/// use oxbloom_test::{ContextRunner, TestRedis};
///
/// # async fn run() {
/// let server = TestRedis::from_env();
/// ContextRunner::new()
///     .config_str(server.config_snippet())
///     .auto_configuration::<RedisAutoConfiguration>()
///     .run(|view| assert!(view.contains::<RedisConnection>()))
///     .await;
/// server.close().await;
/// # }
/// ```
pub struct TestRedis {
    url: String,
    key_prefix: String,
}

impl fmt::Debug for TestRedis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestRedis")
            .field("url", &"<redacted>")
            .field("key_prefix", &self.key_prefix)
            .finish()
    }
}

/// Reads the server URL variable; the panic names the variable and never the value.
fn server_url(var: &str) -> String {
    std::env::var(var).unwrap_or_else(|_| {
        panic!("the environment variable {var} is not set; run `make test-db` or set it to the URL of a Redis server")
    })
}

impl TestRedis {
    /// Takes the server from `OXBLOOM_TEST_REDIS_URL` and a new key prefix. It does not connect.
    ///
    /// # Panics
    ///
    /// Panics naming the variable when it is not set.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a server: run `make test-db` or set OXBLOOM_TEST_REDIS_URL.
    /// # async fn run() {
    /// let server = oxbloom_test::TestRedis::from_env();
    /// server.close().await;
    /// # }
    /// ```
    pub fn from_env() -> TestRedis {
        TestRedis::with_url(server_url(REDIS_ENV))
    }

    fn with_url(url: String) -> TestRedis {
        TestRedis {
            url,
            // No character of it has a meaning in the pattern of `SCAN`.
            key_prefix: format!("oxbloom-test:{}:", unique_suffix()),
        }
    }

    /// The prefix of the keys of this test, which [`close`](TestRedis::close) deletes. Put it
    /// before every key that the test writes itself.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a server: run `make test-db` or set OXBLOOM_TEST_REDIS_URL.
    /// let server = oxbloom_test::TestRedis::from_env();
    /// let key = format!("{}visits", server.key_prefix());
    /// assert!(key.starts_with("oxbloom-test:"));
    /// ```
    pub fn key_prefix(&self) -> &str {
        &self.key_prefix
    }

    /// A `[redis]` section for [`ContextRunner::config_str`](crate::ContextRunner::config_str)
    /// that makes the Redis auto-configuration connect to the server and store the sessions
    /// below [`key_prefix`](TestRedis::key_prefix). Plain `redis` keys and further tables can
    /// follow it. It holds the URL, so do not print it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a server: run `make test-db` or set OXBLOOM_TEST_REDIS_URL.
    /// let server = oxbloom_test::TestRedis::from_env();
    /// let toml = format!("{}command-timeout = \"1s\"\n", server.config_snippet());
    /// assert!(toml.starts_with("[redis]\nurl = \""));
    /// ```
    pub fn config_snippet(&self) -> String {
        format!(
            "[redis]\nurl = {}\nsession.key-prefix = {}\n",
            toml_basic_string(&self.url),
            toml_basic_string(&self.key_prefix)
        )
    }

    /// Deletes every key below [`key_prefix`](TestRedis::key_prefix) and no other. A failure is
    /// reported on stderr with a fixed text, never with the URL.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// // Needs a server: run `make test-db` or set OXBLOOM_TEST_REDIS_URL.
    /// # async fn run() {
    /// let server = oxbloom_test::TestRedis::from_env();
    /// server.close().await;
    /// # }
    /// ```
    pub async fn close(self) {
        if self.delete_keys().await.is_none() {
            eprintln!(
                "oxbloom-test: could not delete the Redis keys below {}",
                self.key_prefix
            );
        }
    }

    /// `None` for any failure: an error could quote parts of the URL.
    async fn delete_keys(&self) -> Option<()> {
        let config = Config::from_str(&self.config_snippet()).ok()?;
        let settings = RedisSettings::from_config(&config).ok()?;
        let mut connection = RedisClient::build(&settings, None).ok()?.connection();
        let mut cursor = 0_u64;
        loop {
            let (next, keys): (u64, Vec<Vec<u8>>) = redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg(format!("{}*", self.key_prefix))
                .arg("COUNT")
                .arg(SCAN_COUNT)
                .query_async(&mut connection)
                .await
                .ok()?;
            if !keys.is_empty() {
                redis::cmd("DEL")
                    .arg(keys)
                    .exec_async(&mut connection)
                    .await
                    .ok()?;
            }
            if next == 0 {
                return Some(());
            }
            cursor = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "redis://app:hunter2@127.0.0.1:1/3";

    #[test]
    fn the_snippet_gives_the_url_and_the_prefix() {
        let server = TestRedis::with_url(URL.to_owned());
        let toml = format!("{}connect-on-startup = false\n", server.config_snippet());
        let settings = RedisSettings::from_config(&Config::from_str(&toml).unwrap()).unwrap();
        assert_eq!(settings.url.expose(), URL);
        assert_eq!(settings.session_key_prefix, server.key_prefix());
        assert!(!settings.connect_on_startup);
    }

    #[test]
    fn every_prefix_is_its_own_and_no_pattern() {
        let (a, b) = (
            TestRedis::with_url(URL.to_owned()),
            TestRedis::with_url(URL.to_owned()),
        );
        assert_ne!(a.key_prefix(), b.key_prefix());
        assert!(
            a.key_prefix()
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b":-_".contains(&c))
        );
    }

    #[test]
    fn debug_hides_the_url() {
        let text = format!("{:?}", TestRedis::with_url(URL.to_owned()));
        assert!(!text.contains("hunter2") && !text.contains("127.0.0.1"));
    }

    #[test]
    fn a_missing_variable_panics_with_its_name() {
        let var = format!("OXBLOOM_TEST_UNSET_{}", unique_suffix());
        let payload = std::panic::catch_unwind(|| server_url(&var)).expect_err("a panic");
        let text = payload.downcast_ref::<String>().expect("a text payload");
        assert!(text.contains(&var), "{text}");
    }

    #[tokio::test]
    async fn an_unreachable_server_does_not_fail_close() {
        TestRedis::with_url(URL.to_owned()).close().await;
    }
}
