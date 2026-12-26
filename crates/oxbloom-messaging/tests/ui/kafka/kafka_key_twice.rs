use oxbloom_messaging::kafka_listeners;

struct Orders;

#[kafka_listeners]
impl Orders {
    #[kafka_listener(topic = "orders", topic = "audit")]
    async fn on_order(&self, _order: u32) -> Result<(), String> {
        Ok(())
    }
}

fn main() {}
