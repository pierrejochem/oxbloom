//! Publishing. The `kafka_conformance_*` tests need the cluster of `compose.test.yaml`
//! (`OXBLOOM_TEST_KAFKA_SERVERS`, and `OXBLOOM_TEST_KAFKA_CERTS` for TLS and SASL, see
//! `make test-db`); the others run without one.
#![cfg(feature = "kafka")]

#[path = "support/kafka.rs"]
mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxbloom_config::Config;
use oxbloom_messaging::kafka::{
    KafkaError, KafkaSettings, KafkaTemplate, TlsMaterial, check_connection,
};
use rdkafka::message::Message;
use support::{Topic, servers, topic_exists, unique_topic};
use tokio::task::JoinSet;

fn settings(servers: &str, lines: &str) -> KafkaSettings {
    let toml = format!("[kafka]\nbootstrap-servers = \"{servers}\"\n{lines}");
    KafkaSettings::from_config(&Config::from_str(&toml).unwrap()).unwrap()
}

fn template(servers: &str) -> KafkaTemplate {
    KafkaTemplate::new(settings(servers, ""), TlsMaterial::default())
}

#[tokio::test]
async fn publish_without_a_broker_fails_within_publish_timeout() {
    let mut settings = settings("127.0.0.1:1", "");
    settings.publish_timeout = Duration::from_millis(300);
    let template = Arc::new(KafkaTemplate::new(settings, TlsMaterial::default()));
    let started = Instant::now();
    let mut publishes = JoinSet::new();
    for _ in 0..20 {
        let template = template.clone();
        publishes.spawn(async move { template.publish("orders", &1).await });
    }
    while let Some(result) = publishes.join_next().await {
        assert_eq!(result.unwrap(), Err(KafkaError::Timeout));
    }
    assert!(started.elapsed() < Duration::from_secs(2));
    let started = Instant::now();
    template.close().await;
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn check_without_a_broker_is_connect() {
    let mut settings = settings("127.0.0.1:1", "");
    settings.connect_timeout = Duration::from_millis(300);
    let template = KafkaTemplate::new(settings, TlsMaterial::default());
    let started = Instant::now();
    assert_eq!(template.check().await, Err(KafkaError::Connect));
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn unserializable_message_is_serialize() {
    // JSON has no keys that are sequences.
    let message = BTreeMap::from([(vec![1], 1)]);
    let result = template("127.0.0.1:1").publish("orders", &message).await;
    assert_eq!(result, Err(KafkaError::Serialize));
}

#[tokio::test]
async fn a_bundle_without_tls_publishes_nothing() {
    let mut settings = settings("127.0.0.1:1", "");
    settings.ssl_bundle = Some("mq".into());
    let template = KafkaTemplate::new(settings, TlsMaterial::default());
    let result = template.publish("orders", &1).await;
    assert_eq!(result, Err(KafkaError::BundleWithoutTls));
    assert_eq!(template.check().await, Err(KafkaError::BundleWithoutTls));
}

#[tokio::test]
async fn debug_of_the_template_holds_no_password() {
    let lines = "[kafka.sasl]\nmechanism = \"plain\"\nusername = \"app\"\npassword = \"hunter2\"";
    let mut settings = settings("broker:9092", lines);
    settings.publish_timeout = Duration::from_millis(100);
    let template = KafkaTemplate::new(settings, TlsMaterial::default());
    // Also with a producer, which holds the password.
    let _ = template.publish("orders", &1).await;
    let shown = format!("{template:?}");
    assert!(!shown.contains("hunter2"), "{shown}");
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_publish_writes_json_and_key() {
    let topic = Topic::create(1).await;
    let template = template(&servers());
    template.check().await.unwrap();
    template.publish(&topic.name, &["a", "b"]).await.unwrap();
    template
        .publish_with_key(&topic.name, "order-7", &7)
        .await
        .unwrap();
    template.close().await;
    // A closed template connects again.
    template.publish(&topic.name, &8).await.unwrap();
    let records = topic.records();
    let read: Vec<_> = records
        .iter()
        .map(|record| (record.key(), record.payload().unwrap()))
        .collect();
    assert_eq!(
        read,
        [
            (None, br#"["a","b"]"#.as_slice()),
            (Some(b"order-7".as_slice()), b"7"),
            (None, b"8"),
        ]
    );
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_unknown_topic_is_unknown_topic() {
    let missing = unique_topic();
    let template = template(&servers());
    // The second publish meets a topic that the producer already knows as missing.
    for _ in 0..2 {
        let result = template.publish(&missing, &1).await;
        assert_eq!(result, Err(KafkaError::UnknownTopic));
    }
    assert!(!topic_exists(&missing));
    // The producer is still usable.
    let topic = Topic::create(1).await;
    assert_eq!(template.publish(&topic.name, &1).await, Ok(()));
    topic.delete().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_too_large_is_too_large() {
    let template = template(&servers());
    let topic = Topic::create_with(1, &[("max.message.bytes", "1000")]).await;
    // Over the limit of the client, and over the one of the topic only. Random bytes are not
    // needed: the producer does not compress.
    for length in [2_000_000, 10_000] {
        let result = template.publish(&topic.name, &"x".repeat(length)).await;
        assert_eq!(result, Err(KafkaError::TooLarge), "{length}");
    }
    assert_eq!(template.publish(&topic.name, &"x").await, Ok(()));
    topic.delete().await;
}

/// The SASL listener of the test cluster.
const SASL_SERVERS: &str = "127.0.0.1:59094";

fn sasl(mechanism: &str, password: &str) -> KafkaSettings {
    let lines = format!(
        "[kafka.sasl]\nmechanism = \"{mechanism}\"\nusername = \"oxbloom\"\n\
         password = \"{password}\""
    );
    settings(SASL_SERVERS, &lines)
}

/// The connection check and one publish of `settings` succeed.
async fn publishes(settings: KafkaSettings, tls: TlsMaterial, topic: &str) {
    assert_eq!(check_connection(&settings, &tls).await, Ok(()));
    let template = KafkaTemplate::new(settings, tls);
    assert_eq!(template.check().await, Ok(()));
    assert_eq!(template.publish(topic, &1).await, Ok(()));
    template.close().await;
}

#[tokio::test]
#[ignore = "needs a Kafka cluster: OXBLOOM_TEST_KAFKA_SERVERS"]
async fn kafka_conformance_tls_and_sasl() {
    let topic = Topic::create(1).await;
    let mut sent = 0;
    #[cfg(feature = "ssl")]
    {
        let certs =
            std::env::var("OXBLOOM_TEST_KAFKA_CERTS").expect("OXBLOOM_TEST_KAFKA_CERTS is not set");
        let ca = std::fs::read_to_string(format!("{certs}/ca.pem")).unwrap();
        let config = format!("[ssl.bundle.pem.mq]\ntrust = '''\n{ca}'''");
        let bundles = oxbloom_ssl::SslBundles::from_config(&Config::from_str(&config).unwrap());
        let tls = TlsMaterial::from_bundle(&bundles.unwrap().get("mq").unwrap()).unwrap();
        let lines = "tls = true\nssl-bundle = \"mq\"";
        publishes(settings("127.0.0.1:59093", lines), tls, &topic.name).await;
        sent += 1;
    }
    for mechanism in ["plain", "scram-sha-256"] {
        let settings_ok = sasl(mechanism, "oxbloom-secret");
        publishes(settings_ok, TlsMaterial::default(), &topic.name).await;
        sent += 1;

        let refused = KafkaTemplate::new(sasl(mechanism, "wrong"), TlsMaterial::default());
        // Also the second publish of a producer, which waits between its attempts.
        for _ in 0..2 {
            let result = refused.publish(&topic.name, &2).await;
            assert_eq!(result, Err(KafkaError::Connect), "{mechanism}");
        }
        assert_eq!(refused.check().await, Err(KafkaError::Connect));
    }
    assert_eq!(topic.records().len(), sent);
    topic.delete().await;
}
