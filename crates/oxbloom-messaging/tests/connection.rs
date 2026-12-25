//! Connecting, without a broker. The certificates are generated when the tests run; no key is
//! committed.
#![cfg(feature = "amqp")]

mod support;

use std::time::{Duration, Instant};

use oxbloom_config::Config;
use oxbloom_messaging::amqp::{AmqpError, AmqpSettings, TlsMaterial, check_connection};
use support::Ca;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

/// What an AMQP client sends first.
const PROTOCOL_HEADER: &[u8] = b"AMQP\x00\x00\x09\x01";
const LIMIT: Duration = Duration::from_secs(10);

fn settings(url: &str) -> AmqpSettings {
    let config = Config::from_str(&format!("[amqp]\nurl = \"{url}\"")).unwrap();
    AmqpSettings::from_config(&config).unwrap()
}

/// A TLS server for one connection. It returns what the client sent first and whether it
/// presented a certificate, or `None` when the handshake failed.
async fn tls_server(acceptor: TlsAcceptor) -> (String, JoinHandle<Option<(Vec<u8>, bool)>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = acceptor.accept(stream).await.ok()?;
        let mut header = vec![0; PROTOCOL_HEADER.len()];
        stream.read_exact(&mut header).await.ok()?;
        let certificate = stream.get_ref().1.peer_certificates().is_some();
        Some((header, certificate))
    });
    // `localhost` may resolve to `::1` first, where nothing listens.
    (format!("amqps://localhost:{port}"), server)
}

async fn received(server: JoinHandle<Option<(Vec<u8>, bool)>>) -> Option<(Vec<u8>, bool)> {
    tokio::time::timeout(LIMIT, server).await.unwrap().unwrap()
}

#[tokio::test]
async fn invalid_url_shows_nothing() {
    for url in [
        "amqp://u:s3cr%40t@[bad",
        "http://u:s3cr%40t@broker",
        "u:s3cr%40t@broker",
    ] {
        let settings = settings(url);
        let error = check_connection(&settings, &TlsMaterial::default())
            .await
            .unwrap_err();
        assert_eq!(error, AmqpError::InvalidUrl, "{url}");
        let shown = format!("{error} {error:?} {settings:?}");
        assert!(!shown.contains("s3cr"), "{shown}");
    }
}

#[tokio::test]
async fn refused_port_is_connect() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let settings = settings(&format!("amqp://u:s3cr%40t@127.0.0.1:{port}"));
    let result = check_connection(&settings, &TlsMaterial::default()).await;
    assert_eq!(result, Err(AmqpError::Connect));
}

#[tokio::test]
async fn silent_server_times_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        // Says nothing and reads until the client hangs up.
        let mut read = Vec::new();
        let _ = stream.read_to_end(&mut read).await;
        read
    });
    let mut settings = settings(&format!("amqp://127.0.0.1:{port}"));
    settings.connect_timeout = Duration::from_millis(300);
    let started = Instant::now();
    let result = check_connection(&settings, &TlsMaterial::default()).await;
    assert_eq!(result, Err(AmqpError::Timeout));
    assert!(started.elapsed() < Duration::from_secs(2));
    // The abandoned attempt closes its socket.
    let read = tokio::time::timeout(LIMIT, server).await.unwrap().unwrap();
    assert!(read.starts_with(PROTOCOL_HEADER));
}

#[tokio::test]
async fn bundle_with_plain_url_is_refused() {
    let mut settings = settings("amqp://127.0.0.1:1");
    settings.ssl_bundle = Some("mq".to_string());
    let result = check_connection(&settings, &TlsMaterial::default()).await;
    assert_eq!(result, Err(AmqpError::BundleWithoutTls));
}

#[tokio::test]
async fn a_bundle_without_its_material_is_refused() {
    // Never fall back to the platform roots when a bundle is configured.
    let mut settings = settings("amqps://127.0.0.1:1");
    settings.ssl_bundle = Some("mq".to_string());
    let result = check_connection(&settings, &TlsMaterial::default()).await;
    assert_eq!(result, Err(AmqpError::Tls));
}

#[test]
fn platform_roots_reach_amqp() {
    support::with_platform_store("platform_roots_reach_amqp", async {
        let ca = Ca::new();
        std::fs::write(std::env::var_os("SSL_CERT_FILE").unwrap(), &ca.pem).unwrap();
        let (url, server) = tls_server(ca.acceptor(false)).await;
        let settings = settings(&url);
        let client =
            tokio::spawn(async move { check_connection(&settings, &TlsMaterial::default()).await });
        assert_eq!(received(server).await.unwrap().0, PROTOCOL_HEADER);
        // The server hangs up before the AMQP handshake.
        assert!(client.await.unwrap().is_err());
    });
}

#[cfg(feature = "ssl")]
mod bundle {
    use super::*;
    use oxbloom_ssl::SslBundles;

    fn material(trust: &Ca, identity: Option<(String, String)>) -> TlsMaterial {
        let identity = identity.map_or(String::new(), |(certificate, key)| {
            format!("certificate = '''\n{certificate}'''\nprivate-key = '''\n{key}'''\n")
        });
        let config = Config::from_str(&format!(
            "[ssl.bundle.pem.mq]\ntrust = '''\n{}'''\n{identity}",
            trust.pem
        ))
        .unwrap();
        let bundle = SslBundles::from_config(&config).unwrap().get("mq").unwrap();
        TlsMaterial::from_bundle(&bundle).unwrap()
    }

    /// Connects with `material` to a server of `ca` and returns what the server saw.
    async fn connect(ca: &Ca, client_auth: bool, material: TlsMaterial) -> Option<(Vec<u8>, bool)> {
        let (url, server) = tls_server(ca.acceptor(client_auth)).await;
        let mut settings = settings(&url);
        settings.ssl_bundle = Some("mq".to_string());
        let client = tokio::spawn(async move { check_connection(&settings, &material).await });
        let seen = received(server).await;
        // The server hangs up before the AMQP handshake.
        assert_eq!(client.await.unwrap(), Err(AmqpError::Connect));
        seen
    }

    #[tokio::test]
    async fn tls_handshake_with_bundle_reaches_amqp() {
        let ca = Ca::new();
        let seen = connect(&ca, false, material(&ca, None)).await;
        assert_eq!(seen, Some((PROTOCOL_HEADER.to_vec(), false)));
    }

    #[tokio::test]
    async fn untrusted_certificate_is_refused() {
        let seen = connect(&Ca::new(), false, material(&Ca::new(), None)).await;
        assert_eq!(seen, None);
    }

    #[tokio::test]
    async fn client_identity_is_presented() {
        let ca = Ca::new();
        let with_identity = material(&ca, Some(ca.client_identity()));
        let seen = connect(&ca, true, with_identity).await;
        assert_eq!(seen, Some((PROTOCOL_HEADER.to_vec(), true)));
    }

    #[tokio::test]
    async fn debug_of_the_material_hides_its_contents() {
        let ca = Ca::new();
        let material = material(&ca, Some(ca.client_identity()));
        assert_eq!(format!("{material:?}"), "TlsMaterial { bundle: true }");
    }
}

/// `check_settings` needs no runtime and no broker.
#[test]
fn check_settings_refuses_values_that_can_never_connect() {
    use oxbloom_messaging::amqp::check_settings;

    let settings =
        |toml: &str| AmqpSettings::from_config(&Config::from_str(toml).unwrap()).unwrap();
    let check = |toml: &str| check_settings(&settings(toml), &TlsMaterial::default());
    assert_eq!(check("[amqp]\nurl = \"amqp://broker\""), Ok(()));
    assert_eq!(
        check("[amqp]\nurl = \"http://broker\""),
        Err(AmqpError::InvalidUrl)
    );
    assert_eq!(
        check("[amqp]\nurl = \"amqp://broker\"\nssl-bundle = \"mq\""),
        Err(AmqpError::BundleWithoutTls)
    );
    assert_eq!(
        check("[amqp]\nurl = \"amqps://broker\"\nssl-bundle = \"mq\""),
        Err(AmqpError::Tls)
    );
}
