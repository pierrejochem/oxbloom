//! Publishing. The `amqp_conformance_*` tests need a broker (`OXBLOOM_TEST_AMQP_URL`, see
//! `make test-db`); the others run without one.
#![cfg(feature = "amqp")]

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lapin::types::{AMQPValue, FieldTable};
use oxbloom_config::Config;
use oxbloom_messaging::amqp::{AmqpError, AmqpSettings, RabbitTemplate, TlsMaterial};
use support::{Broker, Proxy, broker_url, eventually, unique_queue};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

fn settings(url: &str) -> AmqpSettings {
    let config = Config::from_str(&format!("[amqp]\nurl = \"{url}\"")).unwrap();
    AmqpSettings::from_config(&config).unwrap()
}

fn template(url: &str) -> RabbitTemplate {
    RabbitTemplate::new(settings(url), TlsMaterial::default())
}

#[tokio::test]
async fn publish_fails_within_publish_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let _server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            // Says nothing and reads until the client hangs up.
            tokio::spawn(async move { stream.read_to_end(&mut Vec::new()).await });
        }
    });
    let mut settings = settings(&format!("amqp://127.0.0.1:{port}"));
    settings.publish_timeout = Duration::from_millis(300);
    let template = Arc::new(RabbitTemplate::new(settings, TlsMaterial::default()));
    let started = Instant::now();
    // More than there are channels, so some wait for the others.
    let mut publishes = JoinSet::new();
    for _ in 0..20 {
        let template = template.clone();
        publishes.spawn(async move { template.publish("orders", &1).await });
    }
    while let Some(result) = publishes.join_next().await {
        assert_eq!(result.unwrap(), Err(AmqpError::Timeout));
    }
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn unserializable_message_is_serialize() {
    // JSON has no keys that are sequences.
    let message = BTreeMap::from([(vec![1], 1)]);
    let result = template("amqp://127.0.0.1:1")
        .publish("orders", &message)
        .await;
    assert_eq!(result, Err(AmqpError::Serialize));
}

#[tokio::test]
async fn a_name_over_255_bytes_is_publish() {
    let template = template("amqp://127.0.0.1:1");
    let long = "x".repeat(256);
    assert_eq!(template.publish(&long, &1).await, Err(AmqpError::Publish));
    assert_eq!(
        template.publish_to(&long, "key", &1).await,
        Err(AmqpError::Publish)
    );
}

#[tokio::test]
async fn debug_of_the_template_hides_the_url() {
    let shown = format!("{:?}", template("amqp://u:s3cr%40t@broker"));
    assert!(!shown.contains("s3cr"), "{shown}");
    assert!(!shown.contains("broker"), "{shown}");
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_publish_arrives_persistent_json() {
    let broker = Broker::connect().await;
    let queue = broker.queue().await;
    let template = template(&broker_url());
    template.check().await.unwrap();
    template.publish(&queue, &["a", "b"]).await.unwrap();
    let message = broker.get(&queue).await.expect("no message");
    assert_eq!(message.delivery.data, br#"["a","b"]"#);
    let properties = &message.delivery.properties;
    assert_eq!(*properties.delivery_mode(), Some(2));
    assert_eq!(
        properties.content_type().as_ref().map(|t| t.as_str()),
        Some("application/json")
    );
    // Through a named exchange and a routing key.
    assert_eq!(
        template.publish_to("amq.direct", &unique_queue(), &1).await,
        Err(AmqpError::Unroutable),
        "nothing is bound"
    );
    template.close().await;
    // A closed template connects again.
    template.publish(&queue, &2).await.unwrap();
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_unroutable_is_an_error() {
    let broker = Broker::connect().await;
    let queue = broker.queue().await;
    let template = template(&broker_url());
    assert_eq!(
        template.publish(&unique_queue(), &1).await,
        Err(AmqpError::Unroutable)
    );
    // The broker closes the channel of a publish to a missing exchange.
    assert_eq!(
        template.publish_to(&unique_queue(), "key", &1).await,
        Err(AmqpError::Publish)
    );
    assert_eq!(template.publish(&queue, &1).await, Ok(()));
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_refused_message_is_rejected() {
    let broker = Broker::connect().await;
    let mut arguments = FieldTable::default();
    arguments.insert("x-max-length".into(), AMQPValue::LongInt(1));
    arguments.insert(
        "x-overflow".into(),
        AMQPValue::LongString("reject-publish".into()),
    );
    let queue = broker.queue_with(arguments).await;
    let template = template(&broker_url());
    template.publish(&queue, &1).await.unwrap();
    assert_eq!(template.publish(&queue, &2).await, Err(AmqpError::Rejected));
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_concurrent_publishes_each_get_own_result() {
    let broker = Broker::connect().await;
    let queue = broker.queue().await;
    let missing = unique_queue();
    let template = Arc::new(template(&broker_url()));
    let mut publishes = JoinSet::new();
    for number in 0..100 {
        let template = template.clone();
        let target = if number % 2 == 0 { &queue } else { &missing }.clone();
        publishes.spawn(async move { (number, template.publish(&target, &number).await) });
    }
    while let Some(joined) = publishes.join_next().await {
        let (number, result) = joined.unwrap();
        let expected = if number % 2 == 0 {
            Ok(())
        } else {
            Err(AmqpError::Unroutable)
        };
        assert_eq!(result, expected, "publish {number}");
    }
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_dropped_publish_does_not_shift_results() {
    // This checks the results after an abandoned publish. It also passes when its channel is
    // used again too early, because one publish at a time gets its return and confirmation in
    // order. `amqp_conformance_concurrent_publishes_each_get_own_result` catches that.
    let broker = Broker::connect().await;
    let queue = broker.queue().await;
    let proxy = Proxy::start().await;
    let mut settings = settings(&proxy.url);
    settings.publish_timeout = Duration::from_secs(2);
    let template = RabbitTemplate::new(settings, TlsMaterial::default());
    let missing = unique_queue();
    // Once dropped by the caller, once ended by `publish-timeout`.
    for dropped in [true, false] {
        template.publish(&queue, &0).await.unwrap();
        // The broker takes the message; its return and confirmation do not arrive.
        proxy.stall(true);
        if dropped {
            let publish = template.publish(&missing, &1);
            let result = tokio::time::timeout(Duration::from_millis(300), publish).await;
            assert!(result.is_err(), "{result:?}");
        } else {
            let result = template.publish(&missing, &1).await;
            assert_eq!(result, Err(AmqpError::Timeout));
        }
        proxy.stall(false);
        assert_eq!(template.publish(&queue, &2).await, Ok(()));
        assert_eq!(
            template.publish(&missing, &3).await,
            Err(AmqpError::Unroutable)
        );
    }
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_reconnects_after_drop() {
    let broker = Broker::connect().await;
    let queue = broker.queue().await;
    let proxy = Proxy::start().await;
    let template = template(&proxy.url);
    template.publish(&queue, &1).await.unwrap();
    proxy.cut();
    eventually(async || template.publish(&queue, &2).await).await;
    proxy.cut();
    // `check` does not probe, so it can still see the old connection right after the cut.
    eventually(async || {
        template.check().await?;
        template.publish(&queue, &3).await
    })
    .await;
    broker.cleanup().await;
}
