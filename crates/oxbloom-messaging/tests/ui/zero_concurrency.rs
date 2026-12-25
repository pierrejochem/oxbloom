use oxbloom_messaging::amqp_listeners;

struct Orders;

#[amqp_listeners]
impl Orders {
    #[amqp_listener(queue = "orders", concurrency = 0)]
    async fn on_order(&self, _order: u32) -> Result<(), String> {
        Ok(())
    }
}

fn main() {}
