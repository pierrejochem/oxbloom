use oxbloom_messaging::kafka_listener;

struct Orders;

impl Orders {
    #[kafka_listener(topic = "orders")]
    async fn on_order(&self, _order: u32) -> Result<(), String> {
        Ok(())
    }
}

fn main() {}
