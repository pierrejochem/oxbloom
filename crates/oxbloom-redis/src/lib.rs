//! The Redis connection of Oxbloom, built on [`redis`].
//!
//! [`RedisSettings`] reads the `redis.*` keys and [`RedisClient`] builds one multiplexed,
//! reconnecting [`RedisConnection`] from them, which limits every command to
//! `command-timeout`. The crate re-exports `redis` as [`redis`], so an
//! application sends its own commands with the same version as the framework. The TLS stack is
//! rustls with `aws-lc-rs` and the platform root certificates, never `ring`. The cargo feature
//! `ssl` (off by default) adds `TlsMaterial::from_bundle` for the trust roots and client
//! identity of an `oxbloom-ssl` bundle. The cargo feature `session` (off by default) adds
//! `RedisSessionStore`, the session store of `oxbloom-security` on Redis. No error and no `Debug`
//! output contains the URL.
//!
//! # Examples
//!
//! ```
//! // The re-export names the same `redis` the framework uses.
//! use oxbloom_redis::redis;
//!
//! let ping = redis::cmd("PING");
//! assert_eq!(ping.get_packed_command(), b"*1\r\n$4\r\nPING\r\n");
//! ```

mod client;
mod connection;
mod error;
#[cfg(feature = "session")]
mod session;
mod settings;

pub use client::{RedisClient, TlsMaterial};
pub use connection::RedisConnection;
pub use error::RedisError;
pub use redis;
#[cfg(feature = "session")]
pub use session::RedisSessionStore;
pub use settings::{PROPERTIES, RedisSettings};
