//! The Kafka listener container without a broker. `tests/kafka_listener_conformance.rs` has the
//! tests that need one.
#![cfg(feature = "kafka")]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oxbloom_config::Config;
use oxbloom_messaging::kafka::{
    KafkaError, KafkaSettings, KafkaTemplate, Listener, ListenerContainer, Record, TlsMaterial,
};
use rdkafka::bindings::rd_kafka_resp_err_t;
use rdkafka::mocking::MockCluster;
use rdkafka::types::RDKafkaApiKey;

/// Nothing listens on port 1.
fn settings(lines: &str) -> KafkaSettings {
    let toml = format!("[kafka]\nbootstrap-servers = \"127.0.0.1:1\"\n{lines}");
    KafkaSettings::from_config(&Config::from_str(&toml).unwrap()).unwrap()
}

fn listener(topic: &str) -> Listener {
    Listener::new("Orders::on_order", topic, |_| async { Ok(()) })
}

fn container(
    settings: KafkaSettings,
    listeners: Vec<Listener>,
) -> Result<ListenerContainer, KafkaError> {
    ListenerContainer::new(settings, TlsMaterial::default(), listeners)
}

const GROUP: &str = "group-id = \"app\"";

#[test]
fn two_listeners_on_one_topic_are_refused() {
    let listeners = vec![listener("orders"), listener("audit"), listener("orders")];
    let error = container(settings(GROUP), listeners).unwrap_err();
    assert_eq!(error, KafkaError::DuplicateTopic);
    // The dead-letter topic is a topic of its own.
    let listeners = vec![listener("orders"), listener("orders.dlq")];
    assert!(container(settings(GROUP), listeners).is_ok());
}

#[test]
fn listeners_without_group_id_are_refused() {
    let error = container(settings(""), vec![listener("orders")]).unwrap_err();
    assert_eq!(error, KafkaError::NoGroup);
    assert!(container(settings(""), Vec::new()).is_ok());
}

#[test]
fn illegal_or_too_long_topic_is_refused() {
    // With `.dlq` it is one character longer than Kafka takes.
    let long = "x".repeat(246);
    for topic in ["", ".", "..", "a b", "a/b", "^a.*", "ä", "a\0b", &long] {
        let error = container(settings(GROUP), vec![listener(topic)]).unwrap_err();
        assert_eq!(error, KafkaError::InvalidTopic, "{topic:?}");
    }
    // A dead-letter topic has no dead-letter topic of its own.
    let dead_letters = format!("{}.dlq", "x".repeat(245));
    for topic in ["a", "Orders_v1.new-2", &long[..245], &dead_letters] {
        let accepted = container(settings(GROUP), vec![listener(topic)]);
        assert!(accepted.is_ok(), "{topic:?}");
    }
    let error = container(settings(GROUP), vec![listener(&format!("x{dead_letters}"))]);
    assert_eq!(error.unwrap_err(), KafkaError::InvalidTopic);
}

#[test]
fn record_debug_holds_no_body_or_key() {
    let shown = format!("{:?}", Record::new(b"the secret".to_vec()));
    assert!(!shown.contains("secret"), "{shown}");
    // The bytes as a list of numbers.
    assert!(!shown.contains("116"), "{shown}");
    assert!(!shown.contains("key"), "{shown}");
}

#[test]
fn a_container_without_listeners_counts_as_subscribed() {
    assert!(container(settings(""), Vec::new()).unwrap().is_subscribed());
    let one = container(settings(GROUP), vec![listener("orders")]).unwrap();
    assert!(!one.is_subscribed());
}

#[tokio::test]
async fn an_unreachable_cluster_fails_the_start_in_time() {
    let mut settings = settings(GROUP);
    settings.connect_timeout = Duration::from_millis(300);
    let container = container(settings, vec![listener("orders")]).unwrap();
    let started = Instant::now();
    assert_eq!(container.declare().await, Err(KafkaError::Connect));
    assert_eq!(container.start().await, Err(KafkaError::Connect));
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(!container.is_subscribed());
    container.stop().await;
}

#[tokio::test]
async fn without_connect_on_startup_the_start_returns_and_the_stop_is_quick() {
    let lines = format!("{GROUP}\nconnect-on-startup = false");
    let container = container(settings(&lines), vec![listener("orders")]).unwrap();
    let started = Instant::now();
    assert_eq!(container.start().await, Ok(()));
    assert_eq!(container.start().await, Ok(()));
    assert!(!container.is_subscribed());
    container.stop().await;
    container.stop().await;
    assert!(started.elapsed() < Duration::from_secs(2));
    // A stopped container stays stopped.
    assert_eq!(container.start().await, Ok(()));
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let started = Instant::now();
    while !check() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "not in time: {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `librdkafka` never finishes closing a consumer that had a fatal error, so nothing may wait
/// for it.
#[tokio::test]
async fn a_consumer_with_a_fatal_error_is_replaced() {
    let cluster = MockCluster::new(1).unwrap();
    for topic in ["orders", "orders.dlq"] {
        cluster.create_topic(topic, 1, 1).unwrap();
    }
    let mut settings = settings(GROUP);
    settings.bootstrap_servers = cluster.bootstrap_servers();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let listener = Listener::new("Orders::on_order", "orders", {
        let seen = seen.clone();
        move |record| {
            seen.lock().unwrap().push(record.body().to_vec());
            async { Ok(()) }
        }
    });
    // It limits the session as well. The mock cluster waits for about a session before it answers
    // a join that follows a leave.
    let container = container(settings.clone(), vec![listener])
        .unwrap()
        .with_max_poll_interval(Duration::from_secs(6));
    container.start().await.unwrap();
    eventually("the first consumer joins", || container.is_subscribed()).await;
    let template = KafkaTemplate::new(settings, TlsMaterial::default());
    template.publish("orders", &1).await.unwrap();
    eventually("the first record runs", || !seen.lock().unwrap().is_empty()).await;

    // The answer to the next heartbeat.
    cluster.request_errors(
        RDKafkaApiKey::Heartbeat,
        &[rd_kafka_resp_err_t::RD_KAFKA_RESP_ERR_FENCED_INSTANCE_ID],
    );
    eventually("the failure is noticed", || !container.is_subscribed()).await;
    eventually("the second consumer joins", || container.is_subscribed()).await;
    template.publish("orders", &2).await.unwrap();
    eventually("the second record runs", || {
        seen.lock().unwrap().last().unwrap() == b"2"
    })
    .await;
    let started = Instant::now();
    container.stop().await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!container.is_subscribed());
}
