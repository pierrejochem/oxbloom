//! `#[amqp_listeners]`: the generated handlers, driven through `Listener` without a broker.
//! The compile errors are in `tests/ui`.
#![cfg(feature = "amqp")]

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use oxbloom_messaging::__private::call;
use oxbloom_messaging::amqp::{AmqpListeners, Delivery, HandlerError, Listener};
use oxbloom_messaging::amqp_listeners;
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

#[amqp_listeners]
impl Orders {
    #[amqp_listener(queue = "orders")]
    async fn on_order(&self, order: Order) -> Result<(), OutOfStock> {
        self.seen.lock().unwrap().push(order);
        Ok(())
    }

    #[amqp_listener(queue = "sold-out")]
    async fn on_sold_out(&self, _: Order) -> Result<(), OutOfStock> {
        Err(OutOfStock)
    }

    #[oxbloom_messaging::amqp_listener(
        queue = "audit",
        concurrency = 4,
        exchange = "events",
        routing_key = "order.*"
    )]
    async fn audit(&self, mut order: Order, delivery: Delivery) -> Result<(), OutOfStock> {
        order.id += 1;
        self.seen.lock().unwrap().push(order);
        self.bodies.lock().unwrap().push(delivery.body().to_vec());
        Ok(())
    }

    #[retryable(max_attempts = 3, initial = "1ms", max_delay = "1ms")]
    #[amqp_listener(queue = "flaky")]
    async fn flaky(&self, order: Order) -> Result<(), OutOfStock> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(Order { id: order.id });
        Err(OutOfStock)
    }

    #[cfg(any())]
    #[amqp_listener(queue = "absent")]
    async fn absent(&self, _: Order) -> Result<(), OutOfStock> {
        Ok(())
    }

    #[allow(dead_code)]
    fn not_a_listener(&self) {}
}

fn listener(orders: &Arc<Orders>, queue: &str) -> Listener {
    let mut listeners = orders.clone().amqp_listeners().into_iter();
    listeners.find(|l| l.queue() == queue).unwrap()
}

async fn deliver(orders: &Arc<Orders>, queue: &str, body: &str) -> Result<(), HandlerError> {
    let delivery = Delivery::new(body.as_bytes().to_vec());
    call(&listener(orders, queue), delivery).await
}

#[test]
fn listeners_have_the_attribute_values() {
    let listeners = Arc::new(Orders::default()).amqp_listeners();
    let shown: Vec<String> = listeners.iter().map(|l| format!("{l:?}")).collect();
    let queues: Vec<&str> = listeners.iter().map(Listener::queue).collect();
    assert_eq!(queues, ["orders", "sold-out", "audit", "flaky"]);
    assert!(shown[0].contains(r#"name: "Orders::on_order""#));
    assert!(shown[0].contains("concurrency: 1,"));
    assert!(shown[0].contains("binding: None"));
    assert!(shown[2].contains(r#"name: "Orders::audit""#));
    assert!(shown[2].contains("concurrency: 4,"));
    assert!(shown[2].contains(r#"binding: Some(("events", "order.*"))"#));
}

#[tokio::test]
async fn decodes_and_calls() {
    let orders = Arc::new(Orders::default());
    assert_eq!(deliver(&orders, "orders", r#"{"id":7}"#).await, Ok(()));
    assert_eq!(*orders.seen.lock().unwrap(), [Order { id: 7 }]);
}

#[tokio::test]
async fn bad_json_is_decode_and_does_not_call() {
    let orders = Arc::new(Orders::default());
    for body in ["not json", r#"{"id":"seven"}"#, ""] {
        let result = deliver(&orders, "orders", body).await;
        assert_eq!(result, Err(HandlerError::Decode));
    }
    assert!(orders.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn error_text_is_failed() {
    let orders = Arc::new(Orders::default());
    let result = deliver(&orders, "sold-out", r#"{"id":7}"#).await;
    assert_eq!(result, Err(HandlerError::Failed("out of stock".to_owned())));
}

#[tokio::test]
async fn delivery_argument_is_passed() {
    let orders = Arc::new(Orders::default());
    assert_eq!(deliver(&orders, "audit", r#"{"id":7}"#).await, Ok(()));
    assert_eq!(*orders.seen.lock().unwrap(), [Order { id: 8 }]);
    assert_eq!(*orders.bodies.lock().unwrap(), [br#"{"id":7}"#.to_vec()]);
}

#[tokio::test]
async fn retryable_retries_before_failing() {
    let orders = Arc::new(Orders::default());
    let result = deliver(&orders, "flaky", r#"{"id":7}"#).await;
    assert_eq!(result, Err(HandlerError::Failed("out of stock".to_owned())));
    assert_eq!(orders.attempts.load(Ordering::SeqCst), 3);
    let seen = orders.seen.lock().unwrap();
    assert_eq!(*seen, [Order { id: 7 }, Order { id: 7 }, Order { id: 7 }]);
}
