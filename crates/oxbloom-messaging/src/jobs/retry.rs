//! The attempt number of a job message, and how long a failed attempt waits.

use std::time::Duration;

use lapin::types::{AMQPValue, FieldTable};

/// The header with the number of the run that a message is for. The first run has none.
pub(crate) const ATTEMPT_HEADER: &str = "x-oxbloom-attempt";

/// The number of the run that a message with `headers` is for: 1 when the header is missing,
/// not an integer, zero or negative.
pub(crate) fn attempt_of(headers: &FieldTable) -> u32 {
    // Any integer type: a producer or the broker may have picked another one.
    let attempt: i64 = match headers.inner().get(ATTEMPT_HEADER) {
        Some(AMQPValue::ShortShortInt(value)) => (*value).into(),
        Some(AMQPValue::ShortShortUInt(value)) => (*value).into(),
        Some(AMQPValue::ShortInt(value)) => (*value).into(),
        Some(AMQPValue::ShortUInt(value)) => (*value).into(),
        Some(AMQPValue::LongInt(value)) => (*value).into(),
        Some(AMQPValue::LongUInt(value)) => (*value).into(),
        Some(AMQPValue::LongLongInt(value)) => *value,
        _ => 1,
    };
    u32::try_from(attempt.max(1)).unwrap_or(u32::MAX)
}

/// How long a job waits after its failed run `attempt`: the value of that number, and the last
/// one after that. Zero without `delays`, with which a container accepts no job that retries.
pub(crate) fn delay_for(delays: &[Duration], attempt: u32) -> Duration {
    let index = usize::try_from(attempt.saturating_sub(1)).unwrap_or(usize::MAX);
    let delay = delays.get(index).or(delays.last());
    delay.copied().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lapin::types::{AMQPValue, FieldTable};

    use super::{ATTEMPT_HEADER, attempt_of, delay_for};

    fn with_header(value: AMQPValue) -> FieldTable {
        let mut headers = FieldTable::default();
        headers.insert(ATTEMPT_HEADER.into(), value);
        headers
    }

    #[test]
    fn a_message_without_a_usable_header_is_the_first_attempt() {
        assert_eq!(attempt_of(&FieldTable::default()), 1);
        for value in [
            AMQPValue::LongString("7".into()),
            AMQPValue::Boolean(true),
            AMQPValue::LongInt(0),
            AMQPValue::LongInt(-3),
            AMQPValue::LongLongInt(i64::MIN),
        ] {
            assert_eq!(attempt_of(&with_header(value.clone())), 1, "{value:?}");
        }
    }

    #[test]
    fn the_attempt_is_read_from_every_integer_type() {
        for value in [
            AMQPValue::ShortShortInt(7),
            AMQPValue::ShortShortUInt(7),
            AMQPValue::ShortInt(7),
            AMQPValue::ShortUInt(7),
            AMQPValue::LongInt(7),
            AMQPValue::LongUInt(7),
            AMQPValue::LongLongInt(7),
        ] {
            assert_eq!(attempt_of(&with_header(value.clone())), 7, "{value:?}");
        }
        // Too large for the count: still at or above every maximum.
        let huge = with_header(AMQPValue::LongLongInt(i64::MAX));
        assert_eq!(attempt_of(&huge), u32::MAX);
    }

    #[test]
    fn the_last_delay_repeats() {
        let delays = [1, 2].map(Duration::from_secs);
        let waits = [1, 2, 3, u32::MAX].map(|attempt| delay_for(&delays, attempt).as_secs());
        assert_eq!(waits, [1, 2, 2, 2]);
    }

    #[test]
    fn no_delays_and_attempt_zero_do_not_panic() {
        assert_eq!(delay_for(&[], 1), Duration::ZERO);
        assert_eq!(
            delay_for(&[Duration::from_secs(1)], 0),
            Duration::from_secs(1)
        );
    }
}
