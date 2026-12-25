use oxbloom_messaging::amqp_listeners;

struct Order;

struct Orders;

#[amqp_listeners]
impl Orders {
    #[amqp_listener(queue = "orders")]
    async fn on_order(&self, _order: Order) -> Result<(), String> {
        Ok(())
    }
}

fn main() {}
