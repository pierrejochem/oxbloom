//! `#[kafka_listeners]`: the generated handlers, driven through `Listener` without a broker.
//! The compile errors are in `tests/ui/kafka`.
#![cfg(feature = "kafka")]

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use oxbloom_messaging::__private::call_record;
use oxbloom_messaging::kafka::{HandlerError, KafkaListeners, Listener, Record};
use oxbloom_messaging::kafka_listeners;
use oxbloom_tasks::retryable;
use serde::Deserialize;

#[derive(Debug, Deserialize, PartialEq)]
struct Order {
    id: u32,
}

#[derive(Debug)]
struct OutOfStock;

impl fmt::Display for OutOfStock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("out of stock")
    }
}

#[derive(Default)]
struct Orders {
    seen: Mutex<Vec<Order>>,
    bodies: Mutex<Vec<Vec<u8>>>,
    attempts: AtomicUsize,
}

#[kafka_listeners]
impl Orders {
    #[kafka_listener(topic = "orders")]
    async fn on_order(&self, order: Order) -> Result<(), OutOfStock> {
        self.seen.lock().unwrap().push(order);
        Ok(())
    }

    #[kafka_listener(topic = "sold-out")]
    async fn on_sold_out(&self, _: Order) -> Result<(), OutOfStock> {
        Err(OutOfStock)
    }

    #[oxbloom_messaging::kafka_listener(topic = "audit", concurrency = 4)]
    async fn audit(&self, mut order: Order, record: Record) -> Result<(), OutOfStock> {
        order.id += 1;
        self.seen.lock().unwrap().push(order);
        self.bodies.lock().unwrap().push(record.body().to_vec());
        Ok(())
    }

    #[retryable(max_attempts = 3, initial = "1ms", max_delay = "1ms")]
    #[kafka_listener(topic = "flaky")]
    async fn flaky(&self, order: Order) -> Result<(), OutOfStock> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(Order { id: order.id });
        Err(OutOfStock)
    }

    #[cfg(any())]
    #[kafka_listener(topic = "absent")]
    async fn absent(&self, _: Order) -> Result<(), OutOfStock> {
        Ok(())
    }

    #[allow(dead_code)]
    fn not_a_listener(&self) {}
}

fn listener(orders: &Arc<Orders>, topic: &str) -> Listener {
    let mut listeners = orders.clone().kafka_listeners().into_iter();
    listeners.find(|l| l.topic() == topic).unwrap()
}

async fn receive(orders: &Arc<Orders>, topic: &str, body: &str) -> Result<(), HandlerError> {
    let record = Record::new(body.as_bytes().to_vec());
    call_record(&listener(orders, topic), record).await
}

#[test]
fn listeners_are_returned_in_order_with_topic_and_concurrency() {
    let listeners = Arc::new(Orders::default()).kafka_listeners();
    let shown: Vec<String> = listeners.iter().map(|l| format!("{l:?}")).collect();
    let topics: Vec<&str> = listeners.iter().map(Listener::topic).collect();
    assert_eq!(topics, ["orders", "sold-out", "audit", "flaky"]);
    assert!(shown[0].contains(r#"name: "Orders::on_order""#));
    assert!(shown[0].contains("concurrency: 1,"));
    assert!(shown[2].contains(r#"name: "Orders::audit""#));
    assert!(shown[2].contains("concurrency: 4,"));
}

#[tokio::test]
async fn a_call_decodes_the_body_and_passes_the_record() {
    let orders = Arc::new(Orders::default());
    assert_eq!(receive(&orders, "orders", r#"{"id":7}"#).await, Ok(()));
    assert_eq!(receive(&orders, "audit", r#"{"id":7}"#).await, Ok(()));
    let seen = orders.seen.lock().unwrap();
    assert_eq!(*seen, [Order { id: 7 }, Order { id: 8 }]);
    assert_eq!(*orders.bodies.lock().unwrap(), [br#"{"id":7}"#.to_vec()]);
}

#[tokio::test]
async fn a_bad_body_is_a_decode_error() {
    let orders = Arc::new(Orders::default());
    // The empty one is what a record without a body has.
    for body in ["not json", r#"{"id":"seven"}"#, ""] {
        let result = receive(&orders, "orders", body).await;
        assert_eq!(result, Err(HandlerError::Decode));
    }
    assert!(orders.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_error_is_failed_with_its_text() {
    let orders = Arc::new(Orders::default());
    let result = receive(&orders, "sold-out", r#"{"id":7}"#).await;
    assert_eq!(result, Err(HandlerError::Failed("out of stock".to_owned())));
}

#[tokio::test]
async fn retryable_reruns_in_process() {
    let orders = Arc::new(Orders::default());
    let result = receive(&orders, "flaky", r#"{"id":7}"#).await;
    assert_eq!(result, Err(HandlerError::Failed("out of stock".to_owned())));
    assert_eq!(orders.attempts.load(Ordering::SeqCst), 3);
    let seen = orders.seen.lock().unwrap();
    assert_eq!(*seen, [Order { id: 7 }, Order { id: 7 }, Order { id: 7 }]);
}
