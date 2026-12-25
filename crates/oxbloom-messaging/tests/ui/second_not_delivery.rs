use oxbloom_messaging::amqp_listeners;

struct Orders;

#[amqp_listeners]
impl Orders {
    #[amqp_listener(queue = "orders")]
    async fn on_order(&self, _order: u32, _key: String) -> Result<(), String> {
        Ok(())
    }
}

fn main() {}
