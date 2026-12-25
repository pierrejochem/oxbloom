//! Listeners against a real broker (`OXBLOOM_TEST_AMQP_URL`, see `make test-db`).
#![cfg(feature = "amqp")]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lapin::types::{AMQPValue, FieldTable};
use oxbloom_config::Config;
use oxbloom_messaging::amqp::{
    AmqpError, AmqpSettings, Delivery, HandlerError, Listener, ListenerContainer, RabbitTemplate,
    TlsMaterial,
};
use support::{Broker, Proxy, broker_url, eventually, unique_queue};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::sync::{Notify, Semaphore};

fn settings(url: &str) -> AmqpSettings {
    let config = Config::from_str(&format!("[amqp]\nurl = \"{url}\"")).unwrap();
    AmqpSettings::from_config(&config).unwrap()
}

fn container(settings: AmqpSettings, listeners: Vec<Listener>) -> ListenerContainer {
    ListenerContainer::new(settings, TlsMaterial::default(), listeners).unwrap()
}

fn template() -> RabbitTemplate {
    RabbitTemplate::new(settings(&broker_url()), TlsMaterial::default())
}

/// A listener that reports every delivery and answers `Ok`.
fn recorder(queue: &str) -> (Listener, UnboundedReceiver<Delivery>) {
    let (sender, receiver) = unbounded_channel();
    let listener = Listener::new("recorder", queue, move |delivery| {
        let sender = sender.clone();
        async move {
            let _ = sender.send(delivery);
            Ok(())
        }
    });
    (listener, receiver)
}

async fn next<T>(receiver: &mut UnboundedReceiver<T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), receiver.recv())
        .await
        .expect("nothing arrived")
        .unwrap()
}

/// Waits for a message on `queue` and takes it off.
async fn take(broker: &Broker, queue: &str) -> lapin::message::Delivery {
    eventually(async || broker.get(queue).await.ok_or("the queue is empty"))
        .await
        .delivery
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_ok_acks() {
    let broker = Broker::connect().await;
    let queue = broker.listener_queue();
    let (listener, mut received) = recorder(&queue);
    let container = container(settings(&broker_url()), vec![listener]);
    container.start().await.unwrap();
    assert!(container.is_subscribed());
    // A second start changes nothing.
    container.start().await.unwrap();
    let mut headers = FieldTable::default();
    headers.insert("tenant".into(), AMQPValue::LongString("acme".into()));
    headers.insert("attempt".into(), AMQPValue::LongInt(3));
    broker.publish(&queue, b"apple", headers).await;
    let delivery = next(&mut received).await;
    assert_eq!(delivery.body(), b"apple");
    assert_eq!(delivery.routing_key(), queue);
    assert_eq!(delivery.exchange(), "");
    assert!(!delivery.redelivered());
    assert_eq!(delivery.header("tenant"), Some("acme"));
    assert_eq!(delivery.header("attempt"), None, "not a text");
    assert_eq!(delivery.header("missing"), None);
    let shown = format!("{delivery:?}");
    assert!(!shown.contains("acme"), "{shown}");
    container.stop().await;
    assert!(!container.is_subscribed());
    // Without the acknowledgement it would be back on the queue.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(broker.get(&queue).await.is_none());
    assert!(broker.get(&format!("{queue}.dlq")).await.is_none());
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_err_and_panic_go_to_dlq() {
    let broker = Broker::connect().await;
    let queue = broker.listener_queue();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let listener = Listener::new("failing", queue.as_str(), move |delivery| {
        counter.fetch_add(1, Ordering::SeqCst);
        async move {
            match delivery.body() {
                br#""fail""# => Err(HandlerError::Failed("out of stock".to_owned())),
                br#""decode""# => Err(HandlerError::Decode),
                br#""panic""# => panic!("a test panic"),
                _ => Ok(()),
            }
        }
    });
    let container = container(settings(&broker_url()), vec![listener]);
    container.start().await.unwrap();
    let template = template();
    let dead_letters = format!("{queue}.dlq");
    for message in ["fail", "decode", "panic"] {
        template.publish(&queue, message).await.unwrap();
        let dead = take(&broker, &dead_letters).await;
        assert_eq!(dead.data, format!("\"{message}\"").into_bytes());
    }
    // The listener goes on after each of them.
    template.publish(&queue, "fine").await.unwrap();
    eventually(async || match calls.load(Ordering::SeqCst) {
        4 => Ok(()),
        calls => Err(calls),
    })
    .await;
    container.stop().await;
    assert!(broker.get(&queue).await.is_none());
    assert!(broker.get(&dead_letters).await.is_none());
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_dlq_listener_keeps_failing_message() {
    let broker = Broker::connect().await;
    let queue = format!("{}.dlq", broker.listener_queue());
    let (sender, mut received) = unbounded_channel();
    let listener = Listener::new("dead letters", queue.as_str(), move |_| {
        let _ = sender.send(Instant::now());
        async { Err(HandlerError::Failed("still broken".to_owned())) }
    });
    let container = container(settings(&broker_url()), vec![listener]);
    container.declare().await.unwrap();
    template().publish(&queue, "poison").await.unwrap();
    // More redeliveries than the broker's default limit of 20.
    for _ in 0..25 {
        broker.requeue(&queue).await;
    }
    container.start().await.unwrap();
    let first = next(&mut received).await;
    let second = next(&mut received).await;
    assert!(second - first >= Duration::from_millis(900), "no pause");
    container.stop().await;
    assert_eq!(take(&broker, &queue).await.data, br#""poison""#);
    // A dead-letter queue has none of its own.
    let missing = format!("{queue}.dlq");
    assert_eq!(
        template().publish(&missing, &1).await,
        Err(AmqpError::Unroutable)
    );
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_binding_routes_from_topic_exchange() {
    let broker = Broker::connect().await;
    let queue = broker.listener_queue();
    let exchange = unique_queue();
    let (listener, mut received) = recorder(&queue);
    let listener = listener.binding(exchange.as_str(), "order.*");
    let container = container(settings(&broker_url()), vec![listener]);
    container.start().await.unwrap();
    let template = template();
    template
        .publish_to(&exchange, "order.placed", &1)
        .await
        .unwrap();
    let delivery = next(&mut received).await;
    assert_eq!(delivery.exchange(), exchange);
    assert_eq!(delivery.routing_key(), "order.placed");
    assert_eq!(
        template.publish_to(&exchange, "invoice.sent", &1).await,
        Err(AmqpError::Unroutable)
    );
    container.stop().await;
    broker.delete_exchange(&exchange).await;
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_concurrency_is_the_limit() {
    let broker = Broker::connect().await;
    let queue = broker.listener_queue();
    let running = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (sender, mut received) = unbounded_channel();
    let highest = peak.clone();
    let listener = Listener::new("parallel", queue.as_str(), move |_| {
        let (running, highest, sender) = (running.clone(), highest.clone(), sender.clone());
        async move {
            highest.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(200)).await;
            running.fetch_sub(1, Ordering::SeqCst);
            let _ = sender.send(());
            Ok(())
        }
    })
    .concurrency(2);
    let container = container(settings(&broker_url()), vec![listener]);
    container.declare().await.unwrap();
    let template = template();
    for number in 0..6 {
        template.publish(&queue, &number).await.unwrap();
    }
    container.start().await.unwrap();
    for _ in 0..6 {
        next(&mut received).await;
    }
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    container.stop().await;
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_recovers_after_drop_during_handler() {
    let broker = Broker::connect().await;
    let queue = broker.listener_queue();
    let proxy = Proxy::start().await;
    let release = Arc::new(Notify::new());
    let (sender, mut received) = unbounded_channel();
    let gate = release.clone();
    let listener = Listener::new("slow", queue.as_str(), move |delivery: Delivery| {
        let (gate, sender) = (gate.clone(), sender.clone());
        async move {
            let first = !delivery.redelivered() && delivery.body() == b"1";
            let _ = sender.send(delivery);
            if first {
                gate.notified().await;
            }
            Ok(())
        }
    });
    let container = container(settings(&proxy.url), vec![listener]);
    container.start().await.unwrap();
    let template = template();
    template.publish(&queue, &1).await.unwrap();
    assert!(!next(&mut received).await.redelivered());
    proxy.cut();
    // The loss is noticed although the only handler is busy.
    eventually(async || {
        if container.is_subscribed() {
            Err("subscribed")
        } else {
            Ok(())
        }
    })
    .await;
    // Its acknowledgement comes too late, so the message comes again.
    release.notify_one();
    let again = next(&mut received).await;
    assert_eq!(again.body(), b"1");
    assert!(again.redelivered());
    template.publish(&queue, &2).await.unwrap();
    assert_eq!(next(&mut received).await.body(), b"2");
    assert!(container.is_subscribed());
    container.stop().await;
    assert!(broker.get(&queue).await.is_none());
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_redeclares_deleted_queue() {
    let broker = Broker::connect().await;
    let queue = broker.listener_queue();
    let (listener, mut received) = recorder(&queue);
    let container = container(settings(&broker_url()), vec![listener]);
    container.start().await.unwrap();
    broker.delete(&queue).await;
    let template = template();
    eventually(async || template.publish(&queue, &1).await).await;
    assert_eq!(next(&mut received).await.body(), b"1");
    container.stop().await;
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_mismatched_queue_fails_start() {
    let broker = Broker::connect().await;
    // A classic queue.
    let queue = broker.queue().await;
    let (listener, _received) = recorder(&queue);
    let container = container(settings(&broker_url()), vec![listener]);
    assert_eq!(container.start().await, Err(AmqpError::Declaration));
    assert!(!container.is_subscribed());
    assert_eq!(container.declare().await, Err(AmqpError::Declaration));
    broker.delete(&format!("{queue}.dlq")).await;
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_stop_waits_then_unfinished_is_redelivered() {
    let broker = Broker::connect().await;
    let queue = broker.listener_queue();
    let (sender, mut received) = unbounded_channel();
    let listener = Listener::new("shutdown", queue.as_str(), move |delivery: Delivery| {
        let sender = sender.clone();
        async move {
            let _ = sender.send(delivery.clone());
            if delivery.body() == br#""stuck""# {
                std::future::pending::<()>().await;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            Ok(())
        }
    })
    .concurrency(2);
    let mut settings = settings(&broker_url());
    settings.shutdown_timeout = Duration::from_secs(1);
    let container = container(settings, vec![listener]);
    container.declare().await.unwrap();
    let template = template();
    for message in ["quick", "stuck", "waiting"] {
        template.publish(&queue, message).await.unwrap();
    }
    container.start().await.unwrap();
    next(&mut received).await;
    next(&mut received).await;
    let stopping = Instant::now();
    container.stop().await;
    let took = stopping.elapsed();
    assert!(took >= Duration::from_millis(900), "{took:?}");
    assert!(took < Duration::from_millis(1500), "{took:?}");
    assert!(received.try_recv().is_err(), "a handler started after stop");
    let mut left = [
        take(&broker, &queue).await.data,
        take(&broker, &queue).await.data,
    ];
    left.sort();
    assert_eq!(left, [br#""stuck""#.to_vec(), br#""waiting""#.to_vec()]);
    assert!(broker.get(&queue).await.is_none(), "`quick` came again");
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_stop_is_bounded_when_the_broker_hangs() {
    let broker = Broker::connect().await;
    let queue = broker.listener_queue();
    let proxy = Proxy::start().await;
    let started = Arc::new(Semaphore::new(0));
    let signal = started.clone();
    let listener = Listener::new("hanging", queue.as_str(), move |_| {
        signal.add_permits(1);
        std::future::pending()
    });
    let mut settings = settings(&proxy.url);
    settings.shutdown_timeout = Duration::from_millis(500);
    let container = container(settings, vec![listener]);
    container.start().await.unwrap();
    template().publish(&queue, &1).await.unwrap();
    let _ = started.acquire().await.unwrap();
    proxy.stall(true);
    let stopping = Instant::now();
    container.stop().await;
    assert!(stopping.elapsed() < Duration::from_secs(1));
    proxy.cut();
    assert_eq!(take(&broker, &queue).await.data, b"1");
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_declare_false_declares_nothing() {
    let broker = Broker::connect().await;
    let mut settings = settings(&broker_url());
    settings.declare = false;
    let queue = broker.listener_queue();
    let (listener, _received) = recorder(&queue);
    let missing = container(settings.clone(), vec![listener]);
    missing.declare().await.unwrap();
    assert_eq!(missing.start().await, Err(AmqpError::Subscribe));
    let template = template();
    for name in [queue.clone(), format!("{queue}.dlq")] {
        assert_eq!(
            template.publish(&name, &1).await,
            Err(AmqpError::Unroutable),
            "{name} exists"
        );
    }
    // A queue the application did not declare itself, with arguments of its own.
    let existing = broker.queue().await;
    let (listener, mut received) = recorder(&existing);
    let container = container(settings, vec![listener]);
    container.start().await.unwrap();
    template.publish(&existing, &2).await.unwrap();
    assert_eq!(next(&mut received).await.body(), b"2");
    container.stop().await;
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_publish_after_declare_is_routed() {
    let broker = Broker::connect().await;
    let queue = broker.listener_queue();
    let exchange = unique_queue();
    let (listener, _received) = recorder(&queue);
    let listener = listener.binding(exchange.as_str(), "order.#");
    let container = container(settings(&broker_url()), vec![listener]);
    container.declare().await.unwrap();
    assert!(!container.is_subscribed());
    // Declaring again with the same arguments is fine.
    container.declare().await.unwrap();
    let template = template();
    template.publish(&queue, &1).await.unwrap();
    template
        .publish_to(&exchange, "order.placed", &2)
        .await
        .unwrap();
    assert_eq!(take(&broker, &queue).await.data, b"1");
    assert_eq!(take(&broker, &queue).await.data, b"2");
    broker.delete_exchange(&exchange).await;
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_failed_attempts_do_not_redeliver() {
    let broker = Broker::connect().await;
    // The broker drops a message of this queue after its second return.
    let mut arguments = FieldTable::default();
    arguments.insert(
        "x-queue-type".into(),
        AMQPValue::LongString("quorum".into()),
    );
    arguments.insert("x-delivery-limit".into(), AMQPValue::LongInt(1));
    let queue = broker.queue_with(arguments).await;
    template().publish(&queue, &1).await.unwrap();
    let (present, mut received) = recorder(&queue);
    let (missing, _received) = recorder(&unique_queue());
    let mut settings = settings(&broker_url());
    settings.declare = false;
    settings.connect_on_startup = false;
    let container = container(settings, vec![present, missing]);
    container.start().await.unwrap();
    // The attempts are at 0, 0.2, 0.6, 1.4 and 3 seconds.
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert!(!container.is_subscribed());
    container.stop().await;
    assert!(received.try_recv().is_err());
    let message = take(&broker, &queue).await;
    assert_eq!(message.data, b"1");
    assert!(!message.redelivered);
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_lost_connections_count_as_redeliveries() {
    let broker = Broker::connect().await;
    let queue = broker.listener_queue();
    let dead_letters = format!("{queue}.dlq");
    let (listener, _received) = recorder(&queue);
    let container = container(settings(&broker_url()), vec![listener]);
    container.declare().await.unwrap();
    template().publish(&queue, &1).await.unwrap();
    // The first delivery and the broker's default limit of 20 redeliveries.
    for _ in 0..21 {
        broker.lose(&queue).await;
    }
    assert_eq!(take(&broker, &dead_letters).await.data, b"1");
    assert!(broker.get(&queue).await.is_none());
    // A dead-letter queue has no limit.
    template().publish(&dead_letters, &2).await.unwrap();
    for _ in 0..25 {
        broker.lose(&dead_letters).await;
    }
    assert_eq!(take(&broker, &dead_letters).await.data, b"2");
    broker.cleanup().await;
}

#[tokio::test]
#[ignore = "needs a RabbitMQ broker: OXBLOOM_TEST_AMQP_URL"]
async fn amqp_conformance_every_stop_waits() {
    let broker = Broker::connect().await;
    let queue = broker.listener_queue();
    let (sender, mut received) = unbounded_channel();
    let finished = Arc::new(AtomicUsize::new(0));
    let counter = finished.clone();
    let listener = Listener::new("slow", queue.as_str(), move |_| {
        let (sender, counter) = (sender.clone(), counter.clone());
        async move {
            let _ = sender.send(());
            tokio::time::sleep(Duration::from_millis(300)).await;
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });
    let container = container(settings(&broker_url()), vec![listener]);
    container.start().await.unwrap();
    template().publish(&queue, &1).await.unwrap();
    next(&mut received).await;
    let stop = async || {
        container.stop().await;
        finished.load(Ordering::SeqCst)
    };
    assert_eq!(tokio::join!(stop(), stop()), (1, 1));
    broker.cleanup().await;
}
