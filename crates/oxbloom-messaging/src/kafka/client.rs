//! The `librdkafka` configuration, [`TlsMaterial`] and the connection check.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use oxbloom_config::Secret;
use rdkafka::ClientConfig;
use rdkafka::client::ClientContext;
use rdkafka::config::RDKafkaLogLevel;
use rdkafka::consumer::{BaseConsumer, Consumer, ConsumerContext};
use rdkafka::error::RDKafkaErrorCode;

use super::{KafkaError, KafkaSettings, SaslMechanism};

/// The most events of one connection check that are served; more than an attempt queues.
const MAX_QUEUED_EVENTS: u32 = 100;

/// The TLS configuration of the encrypted connections. The default trusts the system root
/// certificates. `Debug` shows only whether a bundle is in it.
///
/// # Examples
///
/// ```
/// use oxbloom_messaging::kafka::TlsMaterial;
///
/// // The system root certificates.
/// let material = TlsMaterial::default();
/// assert_eq!(format!("{material:?}"), "TlsMaterial { bundle: false }");
/// ```
#[derive(Clone, Default)]
pub struct TlsMaterial {
    bundle: Option<Pem>,
}

/// What a bundle holds, as the PEM `librdkafka` takes.
#[derive(Clone)]
// Without the feature `ssl` nothing builds one.
#[cfg_attr(not(feature = "ssl"), allow(dead_code))]
struct Pem {
    trust: Option<String>,
    /// The certificate chain and its private key.
    identity: Option<(String, Secret<String>)>,
}

#[cfg(feature = "ssl")]
impl TlsMaterial {
    /// The material of an SSL bundle: its trust store replaces the system roots and its
    /// identity is the client certificate. A bundle without a trust store keeps the system
    /// roots. Both are read once: a later reload changes nothing here.
    ///
    /// # Errors
    ///
    /// [`KafkaError::Tls`] when the bundle's material is not PEM text.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_config::Config;
    /// use oxbloom_messaging::kafka::TlsMaterial;
    /// use oxbloom_ssl::SslBundles;
    ///
    /// # let generated = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])?;
    /// # let ca_pem = generated.cert.pem();
    /// let config = Config::from_str(&format!("[ssl.bundle.pem.mq]\ntrust = '''\n{ca_pem}'''"))?;
    /// let material = TlsMaterial::from_bundle(&SslBundles::from_config(&config)?.get("mq")?)?;
    /// assert_eq!(format!("{material:?}"), "TlsMaterial { bundle: true }");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn from_bundle(bundle: &oxbloom_ssl::SslBundle) -> Result<Self, KafkaError> {
        let text = |pem| String::from_utf8(pem).map_err(|_| KafkaError::Tls);
        let trust = bundle.trust_pem().map(text).transpose()?;
        let identity = match bundle.identity_pem() {
            Some((chain, key)) => Some((text(chain)?, Secret::new(text(key)?))),
            None => None,
        };
        Ok(Self {
            bundle: Some(Pem { trust, identity }),
        })
    }
}

impl fmt::Debug for TlsMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsMaterial")
            .field("bundle", &self.bundle.is_some())
            .finish()
    }
}

/// The properties every client of `settings` starts from.
///
/// The result holds the password and the private key of a bundle, and its `Debug` output
/// shows the key: never log or print it.
pub(crate) fn client_config(settings: &KafkaSettings, tls: &TlsMaterial) -> ClientConfig {
    client_config_in(settings, tls, |name| std::env::var_os(name).is_some())
}

/// [`client_config`], with `is_set` telling whether an environment variable is set.
fn client_config_in(
    settings: &KafkaSettings,
    tls: &TlsMaterial,
    is_set: impl Fn(&str) -> bool,
) -> ClientConfig {
    let mut config = ClientConfig::new();
    config.set("bootstrap.servers", &settings.bootstrap_servers);
    let protocol = match (settings.tls, settings.sasl.is_some()) {
        (false, false) => "plaintext",
        (false, true) => "sasl_plaintext",
        (true, false) => "ssl",
        (true, true) => "sasl_ssl",
    };
    config.set("security.protocol", protocol);
    if let Some(sasl) = &settings.sasl {
        let mechanism = match sasl.mechanism {
            SaslMechanism::Plain => "PLAIN",
            SaslMechanism::ScramSha256 => "SCRAM-SHA-256",
            SaslMechanism::ScramSha512 => "SCRAM-SHA-512",
        };
        config
            .set("sasl.mechanism", mechanism)
            .set("sasl.username", &sasl.username)
            .set("sasl.password", sasl.password.expose());
    }
    if settings.tls {
        config.set("ssl.endpoint.identification.algorithm", "https");
        let pem = tls.bundle.as_ref();
        match pem.and_then(|pem| pem.trust.as_ref()) {
            // Without a location, it replaces the system roots.
            Some(trust) => {
                config.set("ssl.ca.pem", trust);
            }
            // The vendored OpenSSL finds no system root by itself (ADR 0106). It does follow
            // these two variables.
            None if !is_set("SSL_CERT_FILE") && !is_set("SSL_CERT_DIR") => {
                config.set("ssl.ca.location", "probe");
            }
            None => {}
        }
        if let Some((chain, key)) = pem.and_then(|pem| pem.identity.as_ref()) {
            config
                .set("ssl.certificate.pem", chain)
                .set("ssl.key.pem", key.expose());
        }
    }
    config
}

/// Sends the log of `librdkafka` to `tracing`, with the password taken out of every line.
pub(crate) struct LogContext {
    password: Option<Secret<String>>,
    /// Set when a broker refuses the TLS or SASL handshake. Shared with the owner of the
    /// client, which clears it when a broker confirms something.
    refused: Arc<AtomicBool>,
}

impl LogContext {
    pub(crate) fn new(settings: &KafkaSettings) -> Self {
        Self {
            password: settings.sasl.as_ref().map(|sasl| sasl.password.clone()),
            refused: Arc::default(),
        }
    }

    pub(crate) fn refused(&self) -> Arc<AtomicBool> {
        self.refused.clone()
    }

    fn scrub(&self, text: &str) -> String {
        match &self.password {
            Some(password) if !password.expose().is_empty() => {
                text.replace(password.expose().as_str(), "[REDACTED]")
            }
            _ => text.to_owned(),
        }
    }
}

impl ClientContext for LogContext {
    fn log(&self, level: RDKafkaLogLevel, facility: &str, message: &str) {
        let message = self.scrub(message);
        match level {
            RDKafkaLogLevel::Emerg
            | RDKafkaLogLevel::Alert
            | RDKafkaLogLevel::Critical
            | RDKafkaLogLevel::Error => {
                tracing::error!(target: "librdkafka", "{facility} {message}");
            }
            RDKafkaLogLevel::Warning => {
                tracing::warn!(target: "librdkafka", "{facility} {message}");
            }
            RDKafkaLogLevel::Notice | RDKafkaLogLevel::Info => {
                tracing::info!(target: "librdkafka", "{facility} {message}");
            }
            RDKafkaLogLevel::Debug => {
                tracing::debug!(target: "librdkafka", "{facility} {message}");
            }
        }
    }

    fn error(&self, error: rdkafka::error::KafkaError, reason: &str) {
        if matches!(
            error.rdkafka_error_code(),
            Some(RDKafkaErrorCode::Authentication | RDKafkaErrorCode::SSL)
        ) {
            self.refused.store(true, Ordering::Relaxed);
        }
        let reason = self.scrub(reason);
        tracing::error!(target: "librdkafka", "{error}: {reason}");
    }
}

impl ConsumerContext for LogContext {}

/// Checks, without any I/O, the SSL bundle of `settings` and `tls` against `settings.tls`.
/// A cluster that cannot be reached or that refuses the credentials, and PEM that OpenSSL
/// cannot use, are not noticed; [`check_connection`] does that.
///
/// `tls` is the material of `settings.ssl_bundle`, which the caller resolves.
///
/// # Errors
///
/// - [`KafkaError::BundleWithoutTls`] for a bundle or material without `tls`.
/// - [`KafkaError::Tls`] for a `settings.ssl_bundle` without material.
///
/// # Examples
///
/// ```
/// use oxbloom_config::Config;
/// use oxbloom_messaging::kafka::{KafkaError, KafkaSettings, TlsMaterial, check_settings};
///
/// let config = Config::from_str("[kafka]\nbootstrap-servers = \"a:9092\"")?;
/// let mut settings = KafkaSettings::from_config(&config)?;
/// assert_eq!(check_settings(&settings, &TlsMaterial::default()), Ok(()));
///
/// settings.ssl_bundle = Some("mq".into());
/// let result = check_settings(&settings, &TlsMaterial::default());
/// assert_eq!(result, Err(KafkaError::BundleWithoutTls));
/// # Ok::<(), oxbloom_config::ConfigError>(())
/// ```
pub fn check_settings(settings: &KafkaSettings, tls: &TlsMaterial) -> Result<(), KafkaError> {
    let bundle = settings.ssl_bundle.is_some() || tls.bundle.is_some();
    if bundle && !settings.tls {
        return Err(KafkaError::BundleWithoutTls);
    }
    // Never fall back to the system roots when a bundle is configured.
    if settings.ssl_bundle.is_some() && tls.bundle.is_none() {
        return Err(KafkaError::Tls);
    }
    Ok(())
}

/// The error for a client that cannot be built. The library's error text is dropped: it can
/// quote a property value.
pub(crate) fn creation_error(tls: bool) -> KafkaError {
    if tls {
        KafkaError::Tls
    } else {
        KafkaError::Connect
    }
}

/// Serves the queued log lines of a client without a group, which would be lost with it.
pub(crate) fn serve_log(consumer: &BaseConsumer<LogContext>) {
    // A poll serves one event and returns `None` for it, so `None` is no sign of the end.
    for _ in 0..MAX_QUEUED_EVENTS {
        let _ = consumer.poll(Duration::ZERO);
    }
}

/// Asks the cluster of `settings` for its metadata: whether it is reachable and accepts the
/// credentials and the TLS configuration.
///
/// `tls` is the material of `settings.ssl_bundle`, which the caller resolves. Call it inside a
/// Tokio runtime. The check is limited by `connect-timeout`; a failing one may take all of it.
///
/// # Errors
///
/// - [`KafkaError::BundleWithoutTls`] for a bundle or material without `tls`.
/// - [`KafkaError::Tls`] for a `settings.ssl_bundle` without material, and for a client that
///   cannot be built with `tls`, as with PEM that OpenSSL cannot use.
/// - [`KafkaError::Connect`] for every other failure, a cluster that does not answer in time
///   included.
///
/// # Examples
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use oxbloom_config::Config;
/// use oxbloom_messaging::kafka::{KafkaError, KafkaSettings, TlsMaterial, check_connection};
///
/// let config = Config::from_str(
///     "[kafka]\nbootstrap-servers = \"127.0.0.1:1\"\nconnect-timeout = \"100ms\"",
/// )?;
/// let settings = KafkaSettings::from_config(&config)?;
/// let result = check_connection(&settings, &TlsMaterial::default()).await;
/// assert_eq!(result, Err(KafkaError::Connect));
/// # Ok(())
/// # }
/// ```
pub async fn check_connection(
    settings: &KafkaSettings,
    tls: &TlsMaterial,
) -> Result<(), KafkaError> {
    check_settings(settings, tls)?;
    let config = client_config(settings, tls);
    let context = LogContext::new(settings);
    let (timeout, encrypted) = (settings.connect_timeout, settings.tls);
    // Creating a client, asking and destroying it all block.
    tokio::task::spawn_blocking(move || {
        let consumer: BaseConsumer<LogContext> = config
            .create_with_context(context)
            .map_err(|_| creation_error(encrypted))?;
        let answer = consumer.fetch_metadata(None, timeout);
        serve_log(&consumer);
        answer.map(drop).map_err(|_| KafkaError::Connect)
    })
    .await
    .map_err(|_| KafkaError::Connect)?
}

#[cfg(test)]
mod tests {
    use oxbloom_config::Config;

    use super::*;

    fn settings(lines: &str) -> KafkaSettings {
        let toml = format!("[kafka]\nbootstrap-servers = \"a:9092\"\n{lines}");
        KafkaSettings::from_config(&Config::from_str(&toml).unwrap()).unwrap()
    }

    fn material(trust: Option<&str>, identity: bool) -> TlsMaterial {
        TlsMaterial {
            bundle: Some(Pem {
                trust: trust.map(str::to_owned),
                identity: identity.then(|| ("chain".into(), Secret::new("key".into()))),
            }),
        }
    }

    /// The properties of `lines` and `tls`, with the variables of `set` set.
    fn built(lines: &str, tls: &TlsMaterial, set: &[&str]) -> ClientConfig {
        client_config_in(&settings(lines), tls, |name| set.contains(&name))
    }

    #[test]
    fn a_plain_connection_has_no_tls_or_sasl_property() {
        let config = built("", &TlsMaterial::default(), &[]);
        assert_eq!(config.get("bootstrap.servers"), Some("a:9092"));
        assert_eq!(config.get("security.protocol"), Some("plaintext"));
        assert_eq!(config.get("sasl.mechanism"), None);
        assert_eq!(config.get("ssl.ca.location"), None);
    }

    #[test]
    fn tls_without_a_trust_store_probes_the_system_roots() {
        for tls in [TlsMaterial::default(), material(None, true)] {
            let config = built("tls = true", &tls, &[]);
            assert_eq!(config.get("security.protocol"), Some("ssl"));
            assert_eq!(config.get("ssl.ca.location"), Some("probe"));
            assert_eq!(config.get("ssl.ca.pem"), None);
            assert_eq!(
                config.get("ssl.endpoint.identification.algorithm"),
                Some("https")
            );
        }
    }

    #[test]
    fn the_openssl_variables_are_left_to_openssl() {
        for variable in ["SSL_CERT_FILE", "SSL_CERT_DIR"] {
            let config = built("tls = true", &TlsMaterial::default(), &[variable]);
            assert_eq!(config.get("ssl.ca.location"), None, "{variable}");
        }
    }

    #[test]
    fn a_bundle_gives_its_trust_store_and_identity() {
        let config = built("tls = true", &material(Some("roots"), true), &[]);
        assert_eq!(config.get("ssl.ca.pem"), Some("roots"));
        assert_eq!(config.get("ssl.ca.location"), None);
        assert_eq!(config.get("ssl.certificate.pem"), Some("chain"));
        assert_eq!(config.get("ssl.key.pem"), Some("key"));
    }

    #[test]
    fn sasl_sets_the_mechanism_and_credentials() {
        for (name, property) in [
            ("plain", "PLAIN"),
            ("scram-sha-256", "SCRAM-SHA-256"),
            ("scram-sha-512", "SCRAM-SHA-512"),
        ] {
            let sasl = format!(
                "[kafka.sasl]\nmechanism = \"{name}\"\nusername = \"app\"\npassword = \"pw\""
            );
            let config = built(&sasl, &TlsMaterial::default(), &[]);
            assert_eq!(config.get("security.protocol"), Some("sasl_plaintext"));
            assert_eq!(config.get("sasl.mechanism"), Some(property));
            assert_eq!(config.get("sasl.username"), Some("app"));
            assert_eq!(config.get("sasl.password"), Some("pw"));
            let config = built(&format!("tls = true\n{sasl}"), &TlsMaterial::default(), &[]);
            assert_eq!(config.get("security.protocol"), Some("sasl_ssl"));
        }
    }

    #[test]
    fn librdkafka_takes_every_property() {
        let lines = "tls = true\n[kafka.sasl]\nmechanism = \"scram-sha-256\"\n\
             username = \"app\"\npassword = \"pw\"";
        for tls in [TlsMaterial::default(), material(Some("roots"), true)] {
            assert!(built(lines, &tls, &[]).create_native_config().is_ok());
        }
    }

    #[test]
    fn the_log_context_takes_the_password_out() {
        let lines = "tls = true\n[kafka.sasl]\nmechanism = \"plain\"\n\
             username = \"app\"\npassword = \"hunter2\"";
        let context = LogContext::new(&settings(lines));
        assert_eq!(
            context.scrub("bad hunter2, hunter2"),
            "bad [REDACTED], [REDACTED]"
        );
        assert_eq!(LogContext::new(&settings("")).scrub("kept"), "kept");
    }
}
