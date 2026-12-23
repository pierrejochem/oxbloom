//! The trace id and the span id, and the generation of random ids.

use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::context::TraceParseError;

/// Parses `bytes` as lowercase hexadecimal into a number, or `None` for any other byte. The
/// caller has checked the length, so the number cannot overflow.
pub(super) fn parse_hex(bytes: &[u8]) -> Option<u128> {
    let mut value: u128 = 0;
    for &byte in bytes {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            _ => return None,
        };
        value = (value << 4) | u128::from(digit);
    }
    Some(value)
}

/// Parses exactly `digits` lowercase hexadecimal digits that are not all zero.
fn parse_id(text: &str, digits: usize) -> Result<u128, TraceParseError> {
    let bytes = text.as_bytes();
    if bytes.len() != digits {
        return Err(TraceParseError::Length);
    }
    match parse_hex(bytes) {
        None => Err(TraceParseError::Format),
        Some(0) => Err(TraceParseError::ZeroId),
        Some(value) => Ok(value),
    }
}

/// The identifier of a whole trace: 128 bits, never all zero.
///
/// It is shown as 32 lowercase hexadecimal digits.
///
/// # Examples
///
/// ```
/// use oxbloom_observability::TraceId;
///
/// let id: TraceId = "4bf92f3577b34da6a3ce929d0e0e4736".parse()?;
/// assert_eq!(id.to_string(), "4bf92f3577b34da6a3ce929d0e0e4736");
/// assert!("4BF92F3577B34DA6A3CE929D0E0E4736".parse::<TraceId>().is_err());
/// # Ok::<(), oxbloom_observability::TraceParseError>(())
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TraceId(pub(super) u128);

impl TraceId {
    /// Makes a new random id that is never all zero.
    pub(super) fn generate() -> Self {
        loop {
            let value = (u128::from(draw()) << 64) | u128::from(draw());
            if value != 0 {
                return Self(value);
            }
        }
    }
}

impl fmt::Display for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl fmt::Debug for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TraceId({self})")
    }
}

impl FromStr for TraceId {
    type Err = TraceParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        parse_id(text, 32).map(Self)
    }
}

/// The identifier of one span: 64 bits, never all zero.
///
/// It is shown as 16 lowercase hexadecimal digits.
///
/// # Examples
///
/// ```
/// use oxbloom_observability::SpanId;
///
/// let id: SpanId = "00f067aa0ba902b7".parse()?;
/// assert_eq!(id.to_string(), "00f067aa0ba902b7");
/// assert!("0000000000000000".parse::<SpanId>().is_err());
/// # Ok::<(), oxbloom_observability::TraceParseError>(())
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpanId(pub(super) u64);

impl SpanId {
    /// Makes a new random id that is never all zero.
    pub(super) fn generate() -> Self {
        loop {
            let value = draw();
            if value != 0 {
                return Self(value);
            }
        }
    }
}

impl fmt::Display for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

impl fmt::Debug for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SpanId({self})")
    }
}

impl FromStr for SpanId {
    type Err = TraceParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        // The value fits in 64 bits because the length is 16 digits.
        parse_id(text, 16).map(|value| Self(value as u64))
    }
}

/// One random 64-bit draw: a fresh `RandomState` hasher fed with a global counter and the clock.
fn draw() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(count);
    hasher.write_u128(nanos);
    hasher.finish()
}
