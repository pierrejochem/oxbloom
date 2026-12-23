//! The error of a meter request.

use std::fmt;

/// Why the registry refused to create or find a meter.
///
/// The messages are fixed and never repeat the offending name, tag key or tag value, so an error
/// can be logged without leaking request data.
///
/// ```
/// use oxbloom_observability::{MeterError, MeterRegistry, Tags};
///
/// let registry = MeterRegistry::default();
/// let err = registry.counter("Not Valid", Tags::none()).unwrap_err();
/// assert_eq!(err, MeterError::InvalidName);
/// assert!(!err.to_string().contains("Not Valid"));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MeterError {
    /// The meter name does not match `[a-z][a-z0-9]*(\.[a-z][a-z0-9]*)*` or is longer than 100
    /// characters.
    InvalidName,
    /// A tag key does not match `[a-z][a-z0-9_]*`, or a key is given twice.
    InvalidTag,
    /// The meter has more than 10 tags.
    TooManyTags,
    /// The name is already registered with a different kind or a different set of tag keys.
    Conflict,
}

impl fmt::Display for MeterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidName => "the meter name is not valid",
            Self::InvalidTag => "a tag key is not valid or is given twice",
            Self::TooManyTags => "a meter has at most 10 tags",
            Self::Conflict => {
                "the meter name is registered with another kind or another set of tag keys"
            }
        })
    }
}

impl std::error::Error for MeterError {}
