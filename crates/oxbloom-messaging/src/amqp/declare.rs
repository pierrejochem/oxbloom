//! The queues, exchanges and bindings of the listeners.

use std::time::Duration;

use lapin::options::{ExchangeDeclareOptions, QueueBindOptions, QueueDeclareOptions};
use lapin::types::{AMQPValue, FieldTable, ShortString};
use lapin::{Channel, Connection, ExchangeKind};

use super::{AmqpError, Listener};

/// The end of the name of a dead-letter queue.
const DEAD_LETTER_SUFFIX: &str = ".dlq";

/// The checked names of one listener.
pub(crate) struct Topology {
    pub(crate) queue: ShortString,
    /// The dead-letter queue; `None` when `queue` is one itself.
    dead_letter: Option<ShortString>,
    /// The exchange and the routing key.
    binding: Option<(ShortString, ShortString)>,
}

impl Topology {
    /// Checks the names of `listener`: `lapin` panics on one longer than 255 bytes, and the
    /// broker invents a name for a queue without one and binds nothing to the default
    /// exchange. The name of the dead-letter queue counts only when it is `declared`.
    pub(crate) fn new(listener: &Listener, declared: bool) -> Result<Self, AmqpError> {
        let name = |name: &str| ShortString::try_new(name).map_err(|_| AmqpError::Declaration);
        let exchange = listener.binding.as_ref().map(|(exchange, _)| exchange);
        if listener.queue.is_empty() || exchange.is_some_and(String::is_empty) {
            return Err(AmqpError::Declaration);
        }
        Ok(Self {
            queue: name(&listener.queue)?,
            dead_letter: if declared && !is_dead_letter_queue(&listener.queue) {
                Some(name(&format!("{}{DEAD_LETTER_SUFFIX}", listener.queue))?)
            } else {
                None
            },
            binding: match &listener.binding {
                Some((exchange, routing_key)) => Some((name(exchange)?, name(routing_key)?)),
                None => None,
            },
        })
    }
}

pub(crate) fn is_dead_letter_queue(queue: &str) -> bool {
    queue.ends_with(DEAD_LETTER_SUFFIX)
}

/// Declares everything on a channel of its own. Each answer of the broker is awaited for at
/// most `limit`.
pub(crate) async fn declare(
    connection: &Connection,
    topologies: impl Iterator<Item = &Topology>,
    limit: Duration,
) -> Result<(), AmqpError> {
    let channel = answer(limit, AmqpError::Declaration, connection.create_channel()).await?;
    for topology in topologies {
        let queue = &topology.queue;
        if let Some(dead_letter) = &topology.dead_letter {
            // First, so there is no moment in which a rejected message has no place to go.
            declare_queue(&channel, dead_letter, dead_letter_arguments(), limit).await?;
            declare_queue(&channel, queue, arguments(dead_letter), limit).await?;
        } else {
            declare_queue(&channel, queue, dead_letter_arguments(), limit).await?;
        }
        if let Some((exchange, routing_key)) = &topology.binding {
            let options = ExchangeDeclareOptions {
                durable: true,
                ..ExchangeDeclareOptions::default()
            };
            let declared = channel.exchange_declare(
                exchange.clone(),
                ExchangeKind::Topic,
                options,
                FieldTable::default(),
            );
            answer(limit, AmqpError::Declaration, declared).await?;
            let bound = channel.queue_bind(
                queue.clone(),
                exchange.clone(),
                routing_key.clone(),
                QueueBindOptions::default(),
                FieldTable::default(),
            );
            answer(limit, AmqpError::Declaration, bound).await?;
        }
    }
    Ok(())
}

/// The arguments of a queue whose rejected messages go to `dead_letter`. The queue keeps such
/// a message until the dead-letter queue has confirmed it; that needs `reject-publish`.
fn arguments(dead_letter: &ShortString) -> FieldTable {
    table([
        ("x-queue-type", text("quorum")),
        ("x-dead-letter-exchange", text("")),
        ("x-dead-letter-routing-key", text(dead_letter.as_str())),
        ("x-dead-letter-strategy", text("at-least-once")),
        ("x-overflow", text("reject-publish")),
    ])
}

/// The arguments of a dead-letter queue. Without the limit RabbitMQ 4 drops a message after 20
/// redeliveries, among which it counts a lost connection.
fn dead_letter_arguments() -> FieldTable {
    table([
        ("x-queue-type", text("quorum")),
        ("x-delivery-limit", AMQPValue::LongInt(-1)),
    ])
}

fn text(value: &str) -> AMQPValue {
    AMQPValue::LongString(value.into())
}

fn table<const N: usize>(arguments: [(&str, AMQPValue); N]) -> FieldTable {
    let mut table = FieldTable::default();
    for (name, value) in arguments {
        table.insert(name.into(), value);
    }
    table
}

async fn declare_queue(
    channel: &Channel,
    queue: &ShortString,
    arguments: FieldTable,
    limit: Duration,
) -> Result<(), AmqpError> {
    let options = QueueDeclareOptions {
        durable: true,
        ..QueueDeclareOptions::default()
    };
    let declared = channel.queue_declare(queue.clone(), options, arguments);
    answer(limit, AmqpError::Declaration, declared).await?;
    Ok(())
}

/// Waits at most `limit` for an answer of the broker. Its error text is dropped for `error`.
pub(crate) async fn answer<T>(
    limit: Duration,
    error: AmqpError,
    operation: impl Future<Output = lapin::Result<T>>,
) -> Result<T, AmqpError> {
    tokio::time::timeout(limit, operation)
        .await
        .map_err(|_| AmqpError::Timeout)?
        .map_err(|_| error)
}
