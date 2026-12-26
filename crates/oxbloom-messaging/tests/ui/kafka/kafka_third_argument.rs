use oxbloom_messaging::kafka_listeners;

struct Orders;

#[kafka_listeners]
impl Orders {
    #[kafka_listener(topic = "orders")]
    async fn on_order(&self, _order: u32, _record: oxbloom_messaging::kafka::Record, _more: u32) -> Result<(), String> {
        Ok(())
    }
}

fn main() {}
