//! What the `kafka` build holds: TLS and `zstd` in `librdkafka`. No broker is needed. The
//! certificates are generated when the tests run; no key is committed.
#![cfg(feature = "kafka")]

#[path = "support/ca.rs"]
mod ca;

use std::time::Duration;

use ca::Ca;
use rdkafka::ClientConfig;
use rdkafka::consumer::{BaseConsumer, Consumer};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

const LIMIT: Duration = Duration::from_secs(10);

/// Connects a consumer that trusts `trusted` to a TLS server of `acceptor`, and returns
/// whether the server saw a completed handshake.
async fn handshake(trusted: &Ca, acceptor: TlsAcceptor) -> bool {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        acceptor.accept(stream).await.is_ok()
    });
    let consumer: BaseConsumer = ClientConfig::new()
        .set("bootstrap.servers", format!("localhost:{port}"))
        // Nothing listens on `::1`.
        .set("broker.address.family", "v4")
        .set("security.protocol", "ssl")
        .set("ssl.ca.pem", &trusted.pem)
        .create()
        .unwrap();
    // The server is no broker: the request only makes the client connect, and fails.
    let request = tokio::task::spawn_blocking(move || {
        let _ = consumer.fetch_metadata(None, Duration::from_secs(2));
    });
    let completed = tokio::time::timeout(LIMIT, server).await.unwrap().unwrap();
    request.await.unwrap();
    completed
}

#[tokio::test]
async fn a_tls_handshake_with_a_given_ca_succeeds() {
    let ca = Ca::new();
    assert!(handshake(&ca, ca.acceptor(false)).await);
}

#[tokio::test]
async fn a_tls_handshake_with_another_ca_fails() {
    assert!(!handshake(&Ca::new(), Ca::new().acceptor(false)).await);
}

#[test]
fn zstd_and_tls_are_compiled_in() {
    let config = ClientConfig::new().create_native_config().unwrap();
    let built_in = config.get("builtin.features").unwrap();
    let built_in: Vec<&str> = built_in.split(',').collect();
    for feature in ["ssl", "zstd", "sasl_plain", "sasl_scram"] {
        assert!(
            built_in.contains(&feature),
            "{feature} is not in {built_in:?}"
        );
    }
}
