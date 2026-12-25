use oxbloom_messaging::amqp_listener;

#[amqp_listener(queue = "orders")]
async fn on_order(_order: u32) -> Result<(), String> {
    Ok(())
}

fn main() {}
