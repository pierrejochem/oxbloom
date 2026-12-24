//! `TestRedis`, and a booted application on a real Redis server, `OXBLOOM_TEST_REDIS_URL`: the
//! sessions of several instances and the health endpoint.
//!
//! `make test-db` starts the server of `compose.test.yaml` and runs these tests.

#![cfg(all(feature = "redis", feature = "security", feature = "web"))]

use std::sync::Arc;

use http::StatusCode;
use oxbloom_boot::{ActuatorAutoConfiguration, RedisAutoConfiguration};
use oxbloom_config::Config;
use oxbloom_redis::{RedisClient, RedisConnection, RedisSettings, redis};
use oxbloom_security::{Argon2PasswordEncoder, DelegatingPasswordEncoder, PasswordEncoder};
use oxbloom_test::{RunningApp, TestApp, TestRedis};
use oxbloom_web::{Controller, HttpMethod, Route};
use serde_json::Value;

struct Routes;

impl Controller for Routes {
    fn routes(self: Arc<Self>) -> Vec<Route> {
        vec![Route::new(HttpMethod::Get, "/secret", |_| async {
            "secret"
        })]
    }
}

/// A connection of the test's own to the server of `server`.
fn connection(server: &TestRedis) -> RedisConnection {
    let config = Config::from_str(&server.config_snippet()).unwrap();
    let settings = RedisSettings::from_config(&config).unwrap();
    assert_eq!(settings.session_key_prefix, server.key_prefix());
    RedisClient::build(&settings, None).unwrap().connection()
}

/// Every key that starts with the prefix of `server`.
async fn keys(connection: &mut RedisConnection, prefix: &str) -> Vec<String> {
    redis::cmd("KEYS")
        .arg(format!("{prefix}*"))
        .query_async(connection)
        .await
        .unwrap()
}

/// Writes `count` keys with a short lifetime, so that a failed test leaves nothing for long.
async fn fill(connection: &mut RedisConnection, prefix: &str, count: usize) {
    let mut pipe = redis::pipe();
    for n in 0..count {
        pipe.cmd("SET")
            .arg(format!("{prefix}{n}"))
            .arg("x")
            .arg("EX")
            .arg(60)
            .ignore();
    }
    pipe.exec_async(connection).await.unwrap();
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_test_redis_cleans_up_only_its_keys() {
    let (mine, other) = (TestRedis::from_env(), TestRedis::from_env());
    let (prefix, kept) = (mine.key_prefix().to_owned(), other.key_prefix().to_owned());
    assert_ne!(prefix, kept);
    let mut connection = connection(&mine);
    // More keys than one `SCAN` answers.
    fill(&mut connection, &prefix, 2_500).await;
    fill(&mut connection, &kept, 3).await;

    mine.close().await;
    assert_eq!(keys(&mut connection, &prefix).await.len(), 0);
    assert_eq!(keys(&mut connection, &kept).await.len(), 3);

    other.close().await;
    assert_eq!(keys(&mut connection, &kept).await.len(), 0);
}

/// One instance of an application with form login and its sessions on `server`.
async fn instance(server: &TestRedis) -> RunningApp {
    let password = DelegatingPasswordEncoder::argon2(Argon2PasswordEncoder::new(8, 1, 1).unwrap())
        .encode("wonderland");
    TestApp::secured()
        .config_str(format!(
            "{}[security.session]\nstore = \"memory\"\n\
             [security.form-login]\nenabled = true\n\
             [security.csrf]\ntoken-endpoint = \"/csrf\"\n\
             [security.users.alice]\npassword = \"{password}\"\nroles = [\"USER\"]\n",
            server.config_snippet()
        ))
        .auto_configuration::<RedisAutoConfiguration>()
        .configure(|b| {
            b.instance(Routes)
                .provides(|c: Arc<Routes>| -> Arc<dyn Controller> { c })
        })
        .start()
        .await
}

/// A browser that keeps the session cookie across the instances.
#[derive(Default)]
struct Browser(Option<String>);

impl Browser {
    /// The status, the `Location` header and the body of the answer to a `GET`, or to a form
    /// `POST` with `form`.
    async fn send(
        &mut self,
        app: &RunningApp,
        path: &str,
        form: Option<String>,
    ) -> (StatusCode, String, String) {
        let mut request = match form {
            Some(form) => app
                .client()
                .post(path)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(form),
            None => app.client().get(path),
        }
        .header("accept", "text/html");
        if let Some(cookie) = &self.0 {
            request = request.header("cookie", cookie.clone());
        }
        let response = request.send().await;
        if let Some(set) = response.header("set-cookie") {
            let pair = set.split(';').next().unwrap().to_owned();
            self.0 = (!set.contains("Max-Age=0")).then_some(pair);
        }
        (
            response.status(),
            response.header("location").unwrap_or_default().to_owned(),
            response.text(),
        )
    }

    async fn token(&mut self, app: &RunningApp) -> String {
        let (status, _, body) = self.send(app, "/csrf", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let json: Value = serde_json::from_str(&body).unwrap();
        json["token"].as_str().unwrap().to_owned()
    }

    async fn log_in(&mut self, app: &RunningApp) {
        let token = self.token(app).await;
        let form = format!("username=alice&password=wonderland&_csrf={token}");
        let (status, to, _) = self.send(app, "/login", Some(form)).await;
        assert_eq!(status, StatusCode::FOUND);
        assert!(!to.contains("error"), "{to}");
    }

    async fn log_out(&mut self, app: &RunningApp) {
        let token = self.token(app).await;
        let (status, to, _) = self
            .send(app, "/logout", Some(format!("_csrf={token}")))
            .await;
        assert_eq!((status, to.as_str()), (StatusCode::FOUND, "/login?logout"));
    }

    async fn assert_logged_in(&mut self, app: &RunningApp) {
        let (status, _, body) = self.send(app, "/secret", None).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "secret"));
    }

    async fn assert_logged_out(&mut self, app: &RunningApp) {
        let (status, to, _) = self.send(app, "/secret", None).await;
        assert_eq!((status, to.as_str()), (StatusCode::FOUND, "/login"));
    }
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_login_survives_a_second_instance() {
    let server = TestRedis::from_env();
    let (first, second) = (instance(&server).await, instance(&server).await);
    let mut browser = Browser::default();
    browser.assert_logged_out(&second).await;
    browser.log_in(&first).await;
    browser.assert_logged_in(&first).await;
    browser.assert_logged_in(&second).await;
    let mut connection = connection(&server);
    assert!(!keys(&mut connection, server.key_prefix()).await.is_empty());

    // The session also outlives the instance that created it.
    first.stop().await;
    browser.assert_logged_in(&second).await;
    let third = instance(&server).await;
    browser.assert_logged_in(&third).await;

    second.stop().await;
    third.stop().await;
    server.close().await;
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_logout_on_one_instance_logs_out_the_other() {
    let server = TestRedis::from_env();
    let (first, second) = (instance(&server).await, instance(&server).await);
    let mut browser = Browser::default();
    browser.log_in(&first).await;
    browser.assert_logged_in(&second).await;

    // A second holder of the same cookie, which the logout does not tell to drop it.
    let stolen = browser.0.clone();
    browser.log_out(&second).await;
    for app in [&first, &second] {
        Browser(stolen.clone()).assert_logged_out(app).await;
    }

    first.stop().await;
    second.stop().await;
    server.close().await;
}

#[tokio::test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
async fn redis_conformance_health_is_up() {
    let server = TestRedis::from_env();
    let app = TestApp::web()
        .config_str(format!(
            "[management.health]\nshow-details = \"always\"\n{}",
            server.config_snippet()
        ))
        .auto_configuration::<RedisAutoConfiguration>()
        .auto_configuration::<ActuatorAutoConfiguration>()
        .configure(|b| {
            b.instance(Routes)
                .provides(|c: Arc<Routes>| -> Arc<dyn Controller> { c })
        })
        .start()
        .await;
    let response = app.client().get("/actuator/health").send().await;
    let text = response.text();
    assert_eq!(response.status(), StatusCode::OK, "{text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["components"]["redis"]["status"], "UP", "{body}");
    assert!(!text.contains("redis://"), "{text}");
    let url = std::env::var("OXBLOOM_TEST_REDIS_URL").unwrap();
    let url = url.parse::<http::Uri>().unwrap();
    let address = format!("{}:{}", url.host().unwrap(), url.port_u16().unwrap_or(6379));
    assert!(!text.contains(&address), "{text}");
    app.stop().await;
    server.close().await;
}
