use oxbloom_messaging::amqp_listeners;

struct Orders;

#[amqp_listeners]
impl Orders {
    #[amqp_listener(queue = "orders")]
    async fn on_order(&self) -> Result<(), String> {
        Ok(())
    }
}

fn main() {}
