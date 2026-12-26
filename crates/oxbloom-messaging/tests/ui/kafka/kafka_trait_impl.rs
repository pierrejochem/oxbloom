use oxbloom_messaging::kafka_listeners;

struct Orders;

trait Handles {
    fn handles(&self);
}

#[kafka_listeners]
impl Handles for Orders {
    fn handles(&self) {}
}

fn main() {}
