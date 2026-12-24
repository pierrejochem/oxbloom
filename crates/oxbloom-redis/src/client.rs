//! [`RedisClient`], the configured connection, and its TLS material.

use std::fmt;
use std::time::Duration;

use redis::aio::ConnectionManagerConfig;
use redis::{Client, ClientTlsConfig, ConnectionAddr, TlsCertificates};
use rustls::pki_types::{CertificateDer, pem::PemObject};

use crate::{RedisConnection, RedisError, RedisSettings};

/// The reconnect attempts after a failed one. Small, so that an outage does not keep a command
/// waiting for a long series of delays.
const RECONNECT_RETRIES: usize = 1;

/// The PEM material of a TLS connection. `Debug` never shows its contents.
///
/// # Examples
///
/// ```
/// use oxbloom_redis::TlsMaterial;
///
/// let material = TlsMaterial {
///     trust_pem: Some(b"-----BEGIN CERTIFICATE-----\n...".to_vec()),
///     identity: None,
/// };
/// assert_eq!(
///     format!("{material:?}"),
///     "TlsMaterial { trust_pem: Some(\"<redacted>\"), identity: None }"
/// );
/// ```
#[derive(Clone, Default)]
pub struct TlsMaterial {
    /// The trusted certificates as PEM, or `None` to trust the platform roots. Certificates
    /// given here replace the platform roots: they are then the only trusted ones.
    pub trust_pem: Option<Vec<u8>>,
    /// The client certificate chain and its private key, both as PEM.
    pub identity: Option<(Vec<u8>, Vec<u8>)>,
}

#[cfg(feature = "ssl")]
impl TlsMaterial {
    /// The material of an SSL bundle. A bundle without a trust store keeps the platform roots.
    /// The bundle is read once: a later reload is not followed.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_redis::TlsMaterial;
    /// use oxbloom_ssl::SslBundles;
    ///
    /// # let generated = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])?;
    /// # let ca_pem = generated.cert.pem();
    /// let config = Config::from_str(&format!("[ssl.bundle.pem.cache]\ntrust = '''\n{ca_pem}'''"))?;
    /// let material = TlsMaterial::from_bundle(&SslBundles::from_config(&config)?.get("cache")?);
    /// assert!(material.trust_pem.is_some() && material.identity.is_none());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn from_bundle(bundle: &oxbloom_ssl::SslBundle) -> Self {
        Self {
            trust_pem: bundle.trust_pem(),
            identity: bundle.identity_pem(),
        }
    }
}

impl fmt::Debug for TlsMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const REDACTED: &str = "<redacted>";
        f.debug_struct("TlsMaterial")
            .field("trust_pem", &self.trust_pem.as_ref().map(|_| REDACTED))
            .field(
                "identity",
                &self.identity.as_ref().map(|_| (REDACTED, REDACTED)),
            )
            .finish()
    }
}

/// The configured Redis connection: one multiplexed connection that reconnects by itself.
///
/// The `Debug` output shows the time limits, never the URL.
///
/// # Examples
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use oxbloom_config::Config;
/// use oxbloom_redis::{RedisClient, RedisSettings};
///
/// let config = Config::from_str("[redis]\nurl = \"redis://localhost\"")?;
/// // Building opens no connection and needs no server.
/// let client = RedisClient::build(&RedisSettings::from_config(&config)?, None)?;
/// assert!(!format!("{client:?}").contains("localhost"));
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct RedisClient {
    connection: RedisConnection,
}

impl fmt::Debug for RedisClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisClient")
            .field("command_timeout", &self.command_timeout())
            .finish_non_exhaustive()
    }
}

impl RedisClient {
    /// Builds the connection of `settings`. It connects on first use, so this needs no server.
    ///
    /// `tls` is the material of `settings.ssl_bundle`, which the caller resolves. Without
    /// material, a `rediss://` URL trusts the platform roots. The first `rediss://` client
    /// installs `aws-lc-rs` as the process-wide rustls provider when there is none.
    ///
    /// Call it inside a Tokio runtime, and on the runtime the application keeps running.
    ///
    /// # Errors
    ///
    /// - [`RedisError::Url`] for a URL that is not a usable `redis://` or `rediss://` URL.
    /// - [`RedisError::InsecureTls`] for a URL with the `#insecure` fragment.
    /// - [`RedisError::BundleWithoutTls`] for a bundle or material with a `redis://` URL.
    /// - [`RedisError::Tls`] for unusable PEM, or a `settings.ssl_bundle` without material.
    /// - [`RedisError::Unreachable`] outside a Tokio runtime.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use oxbloom_config::Config;
    /// use oxbloom_redis::{RedisClient, RedisError, RedisSettings};
    ///
    /// let config = Config::from_str("[redis]\nurl = \"rediss://cache/#insecure\"")?;
    /// let settings = RedisSettings::from_config(&config)?;
    /// let err = RedisClient::build(&settings, None).unwrap_err();
    /// assert_eq!(err, RedisError::InsecureTls);
    /// # Ok(())
    /// # }
    /// ```
    pub fn build(
        settings: &RedisSettings,
        tls: Option<TlsMaterial>,
    ) -> Result<RedisClient, RedisError> {
        let url = settings.url.expose().as_str();
        if !url.starts_with("redis://") && !url.starts_with("rediss://") {
            return Err(RedisError::Url);
        }
        let mut client = Client::open(url).map_err(|_| RedisError::Url)?;
        let bundle = tls.is_some() || settings.ssl_bundle.is_some();
        match client.get_connection_info().addr() {
            ConnectionAddr::TcpTls { insecure: true, .. } => return Err(RedisError::InsecureTls),
            ConnectionAddr::TcpTls { .. } => {
                if settings.ssl_bundle.is_some() && tls.is_none() {
                    return Err(RedisError::Tls);
                }
                // An error means another provider was installed meanwhile, which serves too.
                if rustls::crypto::CryptoProvider::get_default().is_none() {
                    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
                }
                if let Some(material) = tls {
                    // `redis` would accept it and then trust no server at all.
                    let no_certificate =
                        |pem: &Vec<u8>| CertificateDer::pem_slice_iter(pem).next().is_none();
                    if material.trust_pem.as_ref().is_some_and(no_certificate) {
                        return Err(RedisError::Tls);
                    }
                    let certificates = TlsCertificates {
                        client_tls: material.identity.map(|(client_cert, client_key)| {
                            ClientTlsConfig {
                                client_cert,
                                client_key,
                            }
                        }),
                        root_cert: material.trust_pem,
                    };
                    let info = client.get_connection_info().clone();
                    client =
                        Client::build_with_tls(info, certificates).map_err(|_| RedisError::Tls)?;
                }
            }
            _ if bundle => return Err(RedisError::BundleWithoutTls),
            _ => {}
        }
        // The connection manager spawns a task, which panics without a runtime.
        tokio::runtime::Handle::try_current().map_err(|_| RedisError::Unreachable)?;
        let config = ConnectionManagerConfig::new()
            .set_number_of_retries(RECONNECT_RETRIES)
            .set_connection_timeout(Some(settings.connect_timeout))
            .set_response_timeout(Some(settings.command_timeout));
        let connection = RedisConnection::new(client, config, settings.command_timeout)
            .map_err(|_| RedisError::Unreachable)?;
        Ok(RedisClient { connection })
    }

    /// The connection, for the application's own commands. It is a cheap clone that shares the
    /// one underlying connection.
    ///
    /// Each command on it is limited to `command-timeout`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use oxbloom_config::Config;
    /// use oxbloom_redis::{RedisClient, RedisSettings, redis};
    ///
    /// let config = Config::from_str("[redis]\nurl = \"redis://localhost\"")?;
    /// let client = RedisClient::build(&RedisSettings::from_config(&config)?, None)?;
    /// let mut connection = client.connection();
    /// let visits: i64 = redis::cmd("INCR").arg("visits").query_async(&mut connection).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn connection(&self) -> RedisConnection {
        self.connection.clone()
    }

    /// The configured `command-timeout`.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use std::time::Duration;
    /// use oxbloom_config::Config;
    /// use oxbloom_redis::{RedisClient, RedisSettings};
    ///
    /// let config = Config::from_str("[redis]\nurl = \"redis://localhost\"")?;
    /// let client = RedisClient::build(&RedisSettings::from_config(&config)?, None)?;
    /// assert_eq!(client.command_timeout(), Duration::from_secs(2));
    /// # Ok(())
    /// # }
    /// ```
    pub fn command_timeout(&self) -> Duration {
        self.connection.command_timeout()
    }

    /// Sends `PING` and waits at most `limit` for the answer, connecting included.
    ///
    /// # Errors
    ///
    /// [`RedisError::TimedOut`] when there is no answer in time, and
    /// [`RedisError::Unreachable`] for every other failure.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use oxbloom_config::Config;
    /// use oxbloom_redis::{RedisClient, RedisSettings};
    ///
    /// let config = Config::from_str("[redis]\nurl = \"redis://localhost\"")?;
    /// let settings = RedisSettings::from_config(&config)?;
    /// let client = RedisClient::build(&settings, None)?;
    /// client.ping(settings.connect_timeout).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn ping(&self, limit: Duration) -> Result<(), RedisError> {
        match tokio::time::timeout(limit, self.connection.ping()).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) if e.is_timeout() => Err(RedisError::TimedOut),
            Ok(Err(_)) => Err(RedisError::Unreachable),
            Err(_) => Err(RedisError::TimedOut),
        }
    }
}
