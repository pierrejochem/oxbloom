//! The listener container without a broker. `tests/listener_conformance.rs` has the tests that
//! need one.
#![cfg(feature = "amqp")]

use std::time::{Duration, Instant};

use oxbloom_config::Config;
use oxbloom_messaging::amqp::{
    AmqpError, AmqpSettings, Delivery, Listener, ListenerContainer, TlsMaterial,
};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

/// Nothing listens on port 1.
const CLOSED: &str = "amqp://127.0.0.1:1";

fn settings(url: &str) -> AmqpSettings {
    let config = Config::from_str(&format!("[amqp]\nurl = \"{url}\"")).unwrap();
    AmqpSettings::from_config(&config).unwrap()
}

fn listener(queue: &str) -> Listener {
    Listener::new("Orders::on_order", queue, |_| async { Ok(()) })
}

fn container(
    settings: AmqpSettings,
    listeners: Vec<Listener>,
) -> Result<ListenerContainer, AmqpError> {
    ListenerContainer::new(settings, TlsMaterial::default(), listeners)
}

#[test]
fn duplicate_queue_is_refused() {
    let listeners = vec![listener("orders"), listener("audit"), listener("orders")];
    let error = container(settings(CLOSED), listeners).unwrap_err();
    assert_eq!(error, AmqpError::DuplicateQueue);
    // The dead-letter queue is a queue of its own.
    let listeners = vec![listener("orders"), listener("orders.dlq")];
    assert!(container(settings(CLOSED), listeners).is_ok());
}

#[test]
fn unusable_names_are_declaration() {
    let long = "x".repeat(256);
    let refused = [
        listener(&long),
        // Only the name of its dead-letter queue is too long.
        listener(&long[..252]),
        listener("orders").binding(long.as_str(), "key"),
        listener("orders").binding("events", long.as_str()),
        // The broker would invent a name.
        listener(""),
        // The default exchange takes no binding.
        listener("orders").binding("", "key"),
    ];
    for listener in refused {
        let shown = format!("{listener:?}");
        let error = container(settings(CLOSED), vec![listener]).unwrap_err();
        assert_eq!(error, AmqpError::Declaration, "{shown}");
    }
    assert!(container(settings(CLOSED), vec![listener(&long[..251])]).is_ok());
    // No dead-letter queue is declared, so its name does not matter.
    let mut undeclared = settings(CLOSED);
    undeclared.declare = false;
    assert!(container(undeclared, vec![listener(&long[..255])]).is_ok());
}

#[tokio::test]
async fn start_fails_against_closed_port() {
    let container = container(settings(CLOSED), vec![listener("orders")]).unwrap();
    assert_eq!(container.start().await, Err(AmqpError::Connect));
    assert!(!container.is_subscribed());
    assert_eq!(container.declare().await, Err(AmqpError::Connect));
    container.stop().await;
}

#[tokio::test]
async fn start_without_connect_on_startup_returns_and_stop_is_prompt() {
    // A broker that accepts the connection and says nothing.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let _server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = silent.accept().await.unwrap();
            tokio::spawn(async move { stream.read_to_end(&mut Vec::new()).await });
        }
    });
    for url in [CLOSED, &format!("amqp://127.0.0.1:{port}")] {
        let mut settings = settings(url);
        settings.connect_on_startup = false;
        let container = container(settings, vec![listener("orders")]).unwrap();
        let started = Instant::now();
        container.start().await.unwrap();
        assert!(started.elapsed() < Duration::from_millis(200), "{url}");
        // Into the first connection attempt, or the pause after it.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!container.is_subscribed());
        let stopping = Instant::now();
        container.stop().await;
        assert!(stopping.elapsed() < Duration::from_secs(1), "{url}");
        assert!(!container.is_subscribed());
    }
}

#[test]
fn debug_of_delivery_hides_body() {
    let delivery = Delivery::new(b"hunter2".to_vec());
    assert_eq!(delivery.body(), b"hunter2");
    assert_eq!(delivery.header("tenant"), None);
    assert!(!delivery.redelivered());
    let shown = format!("{delivery:?}");
    assert!(!shown.contains("hunter2"), "{shown}");
    // Nor as a list of bytes.
    assert!(!shown.contains("104"), "{shown}");
}

#[test]
fn debug_of_the_container_hides_the_url() {
    let container = container(
        settings("amqp://u:s3cr%40t@broker"),
        vec![listener("orders")],
    )
    .unwrap();
    let shown = format!("{container:?}");
    assert!(!shown.contains("s3cr"), "{shown}");
    assert!(!shown.contains("broker"), "{shown}");
}
