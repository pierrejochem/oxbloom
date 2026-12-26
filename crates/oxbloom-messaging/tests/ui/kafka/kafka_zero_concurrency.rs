use oxbloom_messaging::kafka_listeners;

struct Orders;

#[kafka_listeners]
impl Orders {
    #[kafka_listener(topic = "orders", concurrency = 0)]
    async fn on_order(&self, _order: u32) -> Result<(), String> {
        Ok(())
    }
}

fn main() {}
