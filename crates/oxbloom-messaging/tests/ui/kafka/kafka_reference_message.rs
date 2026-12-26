use oxbloom_messaging::kafka_listeners;

struct Orders;

#[kafka_listeners]
impl Orders {
    #[kafka_listener(topic = "orders")]
    async fn on_order(&self, _order: &str) -> Result<(), String> {
        Ok(())
    }
}

fn main() {}
