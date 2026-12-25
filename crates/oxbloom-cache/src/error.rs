//! [`CacheError`], the error of a cache.

use std::fmt;

/// The failure of a cache operation.
///
/// Every variant has a fixed message and no payload, so an error can be logged and shown
/// without leaking a key, a value or a text of a cache server.
///
/// # Examples
///
/// ```
/// use oxbloom_cache::CacheError;
///
/// assert_eq!(CacheError::Store.to_string(), "the cache store failed");
/// let boxed: Box<dyn std::error::Error> = Box::new(CacheError::Key);
/// assert_eq!(boxed.to_string(), "the cache key could not be serialized");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CacheError {
    /// The cache name is empty or holds a character other than ASCII letters, digits, `_`, `.`
    /// and `-`.
    Name,
    /// The key could not be serialized.
    Key,
    /// The value could not be serialized.
    Value,
    /// The store could not do the operation.
    Store,
}

impl fmt::Display for CacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Name => "a cache name holds only ASCII letters, digits, `_`, `.` and `-`",
            Self::Key => "the cache key could not be serialized",
            Self::Value => "the cached value could not be serialized",
            Self::Store => "the cache store failed",
        })
    }
}

impl std::error::Error for CacheError {}
