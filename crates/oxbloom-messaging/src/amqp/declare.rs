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
    /// The wait queues of a job's queue with their TTL in milliseconds, one per delay.
    waits: Vec<(ShortString, u32)>,
}

impl Topology {
    /// Checks the names of `listener`: `lapin` panics on one longer than 255 bytes, and the
    /// broker invents a name for a queue without one and binds nothing to the default
    /// exchange. The name of the dead-letter queue counts only when it is `declared`.
    ///
    /// For jobs, `job` checks the queue names as well, `declared` or not: a retry is published
    /// to them. Jobs that are retried need one of the `delays`.
    pub(crate) fn new(
        listener: &Listener,
        declared: bool,
        delays: &[Duration],
    ) -> Result<Self, AmqpError> {
        let name = |name: &str| ShortString::try_new(name).map_err(|_| AmqpError::Declaration);
        let exchange = listener.binding.as_ref().map(|(exchange, _)| exchange);
        if listener.queue.is_empty() || exchange.is_some_and(String::is_empty) {
            return Err(AmqpError::Declaration);
        }
        let binding = match &listener.binding {
            Some((exchange, routing_key)) => Some((name(exchange)?, name(routing_key)?)),
            None => None,
        };
        if let Some(attempts) = listener.retry {
            if attempts > 1 && delays.is_empty() {
                return Err(AmqpError::Declaration);
            }
            let topology = Self::job(&listener.queue, delays)?;
            return Ok(Self {
                binding,
                ..topology
            });
        }
        Ok(Self {
            queue: name(&listener.queue)?,
            dead_letter: if declared && !is_dead_letter_queue(&listener.queue) {
                Some(name(&format!("{}{DEAD_LETTER_SUFFIX}", listener.queue))?)
            } else {
                None
            },
            binding,
            waits: Vec::new(),
        })
    }

    /// The queues of the jobs on `queue`: itself, its dead-letter queue and one wait queue for
    /// each distinct delay. It refuses what `new` refuses, a dead-letter queue, and a delay
    /// that is not 1 to `u32::MAX` milliseconds.
    pub(crate) fn job(queue: &str, delays: &[Duration]) -> Result<Self, AmqpError> {
        let name = |name: String| ShortString::try_new(name).map_err(|_| AmqpError::Declaration);
        if queue.is_empty() || is_dead_letter_queue(queue) {
            return Err(AmqpError::Declaration);
        }
        let mut waits: Vec<(ShortString, u32)> = Vec::new();
        for delay in delays {
            let ttl = u32::try_from(delay.as_millis()).map_err(|_| AmqpError::Declaration)?;
            if ttl == 0 {
                return Err(AmqpError::Declaration);
            }
            if waits.iter().all(|(_, other)| *other != ttl) {
                waits.push((name(wait_queue_name(queue, *delay))?, ttl));
            }
        }
        Ok(Self {
            queue: name(queue.to_string())?,
            dead_letter: Some(name(format!("{queue}{DEAD_LETTER_SUFFIX}"))?),
            binding: None,
            waits,
        })
    }
}

/// The name of the queue on which a failed job of `queue` waits for `delay`. The delay is in
/// the name, so another setting never clashes with a queue that exists.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use oxbloom_messaging::jobs::wait_queue_name;
///
/// let name = wait_queue_name("mail", Duration::from_secs(10));
/// assert_eq!(name, "mail.retry.10000");
/// ```
pub fn wait_queue_name(queue: &str, delay: Duration) -> String {
    format!("{queue}.retry.{}", delay.as_millis())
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
        // After the queue they give their messages back to.
        for (wait, ttl) in &topology.waits {
            declare_queue(&channel, wait, wait_arguments(queue, *ttl), limit).await?;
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

/// The arguments of a wait queue: a message stays for `ttl` milliseconds and then goes back to
/// `queue`, which it does not leave before `queue` has confirmed it.
fn wait_arguments(queue: &ShortString, ttl: u32) -> FieldTable {
    table([
        ("x-queue-type", text("quorum")),
        ("x-message-ttl", AMQPValue::LongLongInt(ttl.into())),
        ("x-dead-letter-exchange", text("")),
        ("x-dead-letter-routing-key", text(queue.as_str())),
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{Topology, wait_queue_name};

    #[test]
    fn a_wait_queue_is_named_by_its_delay_in_milliseconds() {
        let name = wait_queue_name("mail", Duration::from_secs(10));
        assert_eq!(name, "mail.retry.10000");
    }

    #[test]
    fn equal_delays_give_one_wait_queue() {
        let delays = [10, 60, 10, 60].map(Duration::from_secs);
        let topology = Topology::job("mail", &delays).unwrap();
        let waits: Vec<_> = topology
            .waits
            .iter()
            .map(|(name, ttl)| (name.as_str(), *ttl))
            .collect();
        assert_eq!(
            waits,
            [("mail.retry.10000", 10_000), ("mail.retry.60000", 60_000)]
        );
    }
}
