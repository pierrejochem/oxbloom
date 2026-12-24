//! `RedisHealthIndicator` without a Redis server: the name and the fixed failure texts.

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use oxbloom_actuator::{HealthIndicator, RedisHealthIndicator, Status};
use oxbloom_config::Config;
use oxbloom_redis::{RedisClient, RedisSettings};
use serde_json::json;

fn indicator(port: u16, timeout: Duration) -> RedisHealthIndicator {
    let url = format!("[redis]\nurl = \"redis://app:hunter2@127.0.0.1:{port}\"");
    let settings = RedisSettings::from_config(&Config::from_str(&url).unwrap()).unwrap();
    let client = RedisClient::build(&settings, None).unwrap();
    RedisHealthIndicator::new(Arc::new(client.connection()), timeout)
}

#[tokio::test]
async fn a_closed_port_is_down_with_fixed_text() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let indicator = indicator(port, Duration::from_secs(2));
    assert_eq!(indicator.name(), "redis");
    let health = indicator.health().await;
    assert_eq!(health.status, Status::Down);
    assert_eq!(json!(health.details), json!({"error": "connection failed"}));
}

#[tokio::test]
async fn a_silent_server_is_timed_out() {
    // Never accepted: the kernel completes the handshake and nothing answers.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let health = indicator(port, Duration::from_millis(200)).health().await;
    assert_eq!(health.status, Status::Down);
    assert_eq!(json!(health.details), json!({"error": "timed out"}));
}
