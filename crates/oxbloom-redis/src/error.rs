//! [`RedisError`], the error of the connection.

use std::fmt;

/// The failure of building or checking the Redis connection.
///
/// Every variant has a fixed message and no payload, so an error can be logged and shown
/// without leaking the URL, a host name, a password or a text of the server.
///
/// # Examples
///
/// ```
/// use oxbloom_redis::RedisError;
///
/// assert_eq!(RedisError::Unreachable.to_string(), "could not reach Redis");
/// let boxed: Box<dyn std::error::Error> = Box::new(RedisError::TimedOut);
/// assert_eq!(boxed.to_string(), "Redis did not answer in time");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RedisError {
    /// The URL is not a usable `redis://` or `rediss://` URL.
    Url,
    /// The TLS material of the SSL bundle is missing or unusable.
    Tls,
    /// The URL has the `#insecure` fragment, which turns certificate checks off.
    InsecureTls,
    /// An SSL bundle is set and the URL is not `rediss://`.
    BundleWithoutTls,
    /// The server could not be reached or refused the command, or there is no Tokio runtime to
    /// connect on.
    Unreachable,
    /// The server did not answer within the time limit.
    TimedOut,
}

impl fmt::Display for RedisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Url => "the Redis URL is invalid; use `redis://` or `rediss://`",
            Self::Tls => "the TLS configuration of Redis is unusable",
            Self::InsecureTls => "the `#insecure` fragment of the Redis URL is not allowed",
            Self::BundleWithoutTls => "an SSL bundle for Redis needs a `rediss://` URL",
            Self::Unreachable => "could not reach Redis",
            Self::TimedOut => "Redis did not answer in time",
        })
    }
}

impl std::error::Error for RedisError {}
