//! Opening a connection, and [`TlsMaterial`].

use std::fmt;

use lapin::tcp::OwnedTLSConfig;
use lapin::uri::{AMQPScheme, AMQPUri};
use lapin::{Connection, ConnectionProperties};

use super::{AmqpError, AmqpSettings};

/// The TLS configuration of the `amqps://` connections. The default trusts the platform root
/// certificates. `Debug` shows only whether a bundle is in it.
///
/// # Examples
///
/// ```
/// use oxbloom_messaging::amqp::TlsMaterial;
///
/// // The platform root certificates.
/// let material = TlsMaterial::default();
/// assert_eq!(format!("{material:?}"), "TlsMaterial { bundle: false }");
/// ```
#[derive(Clone, Default)]
pub struct TlsMaterial {
    /// The connector of a bundle's client configuration.
    #[cfg(feature = "ssl")]
    bundle: Option<tcp_stream::RustlsConnector>,
}

#[cfg(feature = "ssl")]
impl TlsMaterial {
    /// The material of an SSL bundle: its client configuration, so the bundle's trust store
    /// replaces the platform roots and its identity is the client certificate. A bundle
    /// without a trust store keeps the platform roots. The trust store is read once: a later
    /// reload changes the identity only.
    ///
    /// # Errors
    ///
    /// [`AmqpError::Tls`] when the bundle gives no client configuration.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::amqp::TlsMaterial;
    /// use oxbloom_ssl::SslBundles;
    ///
    /// # let generated = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])?;
    /// # let ca_pem = generated.cert.pem();
    /// let config = Config::from_str(&format!("[ssl.bundle.pem.mq]\ntrust = '''\n{ca_pem}'''"))?;
    /// let material = TlsMaterial::from_bundle(&SslBundles::from_config(&config)?.get("mq")?)?;
    /// assert_eq!(format!("{material:?}"), "TlsMaterial { bundle: true }");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn from_bundle(bundle: &oxbloom_ssl::SslBundle) -> Result<Self, AmqpError> {
        let config = bundle.client_config().map_err(|_| AmqpError::Tls)?;
        Ok(Self {
            bundle: Some(config.into()),
        })
    }
}

impl TlsMaterial {
    fn has_bundle(&self) -> bool {
        #[cfg(feature = "ssl")]
        return self.bundle.is_some();
        #[cfg(not(feature = "ssl"))]
        false
    }
}

impl fmt::Debug for TlsMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsMaterial")
            .field("bundle", &self.has_bundle())
            .finish()
    }
}

/// The URL of `settings`, when it and the TLS settings can be used to connect. No I/O.
fn parse(settings: &AmqpSettings, tls: &TlsMaterial) -> Result<AMQPUri, AmqpError> {
    // The parser's message is dropped: nothing of the URL leaves this function.
    let uri: AMQPUri = settings
        .url
        .expose()
        .parse()
        .map_err(|_| AmqpError::InvalidUrl)?;
    let bundle = settings.ssl_bundle.is_some() || tls.has_bundle();
    if bundle && uri.scheme != AMQPScheme::AMQPS {
        return Err(AmqpError::BundleWithoutTls);
    }
    // Never fall back to the platform roots when a bundle is configured.
    if settings.ssl_bundle.is_some() && !tls.has_bundle() {
        return Err(AmqpError::Tls);
    }
    Ok(uri)
}

/// Checks, without any I/O, what would make every connection with `settings` and `tls` fail:
/// the syntax and scheme of the URL, and the SSL bundle against the two. A broker that cannot be
/// reached or that refuses the credentials is not noticed; [`check_connection`] does that.
///
/// `tls` is the material of `settings.ssl_bundle`, which the caller resolves.
///
/// # Errors
///
/// - [`AmqpError::InvalidUrl`] for a URL that is not a usable `amqp://` or `amqps://` URL.
/// - [`AmqpError::BundleWithoutTls`] for a bundle or material with an `amqp://` URL.
/// - [`AmqpError::Tls`] for a `settings.ssl_bundle` without material.
///
/// # Examples
///
/// ```
/// use oxbloom_config::Config;
/// use oxbloom_messaging::amqp::{AmqpError, AmqpSettings, TlsMaterial, check_settings};
///
/// let config = Config::from_str("[amqp]\nurl = \"amqp://broker\"")?;
/// let settings = AmqpSettings::from_config(&config)?;
/// assert_eq!(check_settings(&settings, &TlsMaterial::default()), Ok(()));
///
/// let config = Config::from_str("[amqp]\nurl = \"http://broker\"")?;
/// let settings = AmqpSettings::from_config(&config)?;
/// let result = check_settings(&settings, &TlsMaterial::default());
/// assert_eq!(result, Err(AmqpError::InvalidUrl));
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
pub fn check_settings(settings: &AmqpSettings, tls: &TlsMaterial) -> Result<(), AmqpError> {
    parse(settings, tls).map(drop)
}

/// Opens one connection, within `connect-timeout` in all: address lookup, TCP, TLS and the
/// AMQP handshake. It does not reconnect by itself.
pub(crate) async fn connect(
    settings: &AmqpSettings,
    tls: &TlsMaterial,
) -> Result<Connection, AmqpError> {
    let mut uri = parse(settings, tls)?;
    // The settings keep the heartbeat within 1 to 65535 seconds.
    uri.query.heartbeat = Some(u16::try_from(settings.heartbeat.as_secs()).unwrap_or(u16::MAX));
    tokio::time::timeout(settings.connect_timeout, open(uri, tls))
        .await
        .map_err(|_| AmqpError::Timeout)?
        .map_err(|_| AmqpError::Connect)
}

async fn open(uri: AMQPUri, tls: &TlsMaterial) -> lapin::Result<Connection> {
    let runtime = lapin::runtime::default_runtime()?;
    #[cfg(feature = "ssl")]
    if let Some(connector) = tls.bundle.clone() {
        // `lapin` takes no rustls configuration of its own, so the transport is opened here.
        return Connection::connector(
            uri,
            runtime,
            async move |uri, runtime| {
                let host = uri.authority.host;
                let mut last = std::io::Error::from(std::io::ErrorKind::NotFound);
                for address in tokio::net::lookup_host((host.as_str(), uri.authority.port)).await? {
                    match lapin::AsyncTcpStream::connect(&runtime, address).await {
                        Ok(stream) => return Ok(stream.into_rustls(&connector, &host).await?),
                        Err(error) => last = error,
                    }
                }
                Err(last.into())
            },
            ConnectionProperties::default(),
        )
        .await;
    }
    #[cfg(not(feature = "ssl"))]
    let _ = tls;
    // The platform root certificates. No automatic recovery.
    Connection::connect_uri_with_config(
        uri,
        ConnectionProperties::default(),
        OwnedTLSConfig::default(),
        runtime,
    )
    .await
}

/// Connects with `settings` and closes the connection again: whether the broker is reachable
/// and accepts the credentials, the virtual host and the TLS configuration.
///
/// `tls` is the material of `settings.ssl_bundle`, which the caller resolves. Call it inside a
/// Tokio runtime with the time and IO drivers. Connecting is limited by `connect-timeout`, and
/// so is closing.
///
/// # Errors
///
/// - [`AmqpError::InvalidUrl`] for a URL that is not a usable `amqp://` or `amqps://` URL.
/// - [`AmqpError::BundleWithoutTls`] for a bundle or material with an `amqp://` URL.
/// - [`AmqpError::Tls`] for a `settings.ssl_bundle` without material.
/// - [`AmqpError::Timeout`] when the broker does not answer in time.
/// - [`AmqpError::Connect`] for every other failure.
///
/// # Examples
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use oxbloom_config::Config;
/// use oxbloom_messaging::amqp::{AmqpError, AmqpSettings, TlsMaterial, check_connection};
///
/// let config = Config::from_str("[amqp]\nurl = \"not a URL\"")?;
/// let settings = AmqpSettings::from_config(&config)?;
/// let result = check_connection(&settings, &TlsMaterial::default()).await;
/// assert_eq!(result, Err(AmqpError::InvalidUrl));
/// # Ok(())
/// # }
/// ```
pub async fn check_connection(settings: &AmqpSettings, tls: &TlsMaterial) -> Result<(), AmqpError> {
    let connection = connect(settings, tls).await?;
    // The check has succeeded; a close that fails or hangs changes nothing about that.
    let _ =
        tokio::time::timeout(settings.connect_timeout, connection.close(200, "OK".into())).await;
    Ok(())
}
