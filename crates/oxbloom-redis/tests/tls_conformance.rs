//! `rediss://` against a real Redis server, `OXBLOOM_TEST_REDIS_URL`, through a TLS proxy that
//! the test starts in front of it.
//!
//! `make test-db` starts the server of `compose.test.yaml` and runs these tests. The
//! certificates are generated when the tests run; no key is committed.

mod support;

use std::sync::Arc;
use std::time::Duration;

use oxbloom_config::Config;
use oxbloom_redis::redis::{Client, ConnectionAddr};
use oxbloom_redis::{RedisClient, RedisError, RedisSettings, TlsMaterial, redis};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::ServerConfig;
use rustls::pki_types::PrivateKeyDer;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

const LIMIT: Duration = Duration::from_secs(5);

/// A test CA that signs `localhost` server certificates.
struct Ca {
    issuer: Issuer<'static, KeyPair>,
    pem: String,
}

impl Ca {
    fn new() -> Self {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let pem = params.self_signed(&key).unwrap().pem();
        Self {
            issuer: Issuer::new(params, key),
            pem,
        }
    }

    fn acceptor(&self) -> TlsAcceptor {
        let key = KeyPair::generate().unwrap();
        let certificate = CertificateParams::new(vec!["localhost".to_string()])
            .unwrap()
            .signed_by(&key, &self.issuer)
            .unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.der().clone()],
                PrivateKeyDer::Pkcs8(key.serialize_der().into()),
            )
            .unwrap();
        TlsAcceptor::from(Arc::new(config))
    }
}

/// Starts a proxy with a certificate of `ca` in front of the test server and returns the
/// `rediss://` URL of the proxy, with the credentials and the database of the server URL.
async fn proxy(ca: &Ca) -> String {
    let url = std::env::var("OXBLOOM_TEST_REDIS_URL")
        .expect("set OXBLOOM_TEST_REDIS_URL to run the Redis conformance tests");
    let client = Client::open(url.as_str())
        .unwrap_or_else(|_| panic!("OXBLOOM_TEST_REDIS_URL is not a Redis URL"));
    let ConnectionAddr::Tcp(host, port) = client.get_connection_info().addr().clone() else {
        panic!("OXBLOOM_TEST_REDIS_URL must be a `redis://` URL");
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let own_port = listener.local_addr().unwrap().port();
    let acceptor = ca.acceptor();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (acceptor, host) = (acceptor.clone(), host.clone());
            tokio::spawn(async move {
                // A client that does not trust the certificate ends the handshake.
                let Ok(mut client) = acceptor.accept(stream).await else {
                    return;
                };
                let mut server = TcpStream::connect((host, port)).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
            });
        }
    });
    let rest = url.strip_prefix("redis://").unwrap();
    let (user, rest) = match rest.rsplit_once('@') {
        Some((user, rest)) => (format!("{user}@"), rest),
        None => (String::new(), rest),
    };
    let database = rest.split_once('/').map_or("", |(_, database)| database);
    format!("rediss://{user}localhost:{own_port}/{database}")
}

fn client(url: &str, trust: Option<&Ca>) -> RedisClient {
    let config = Config::from_str(&format!("[redis]\nurl = \"{url}\"")).unwrap();
    let material = trust.map(|ca| TlsMaterial {
        trust_pem: Some(ca.pem.clone().into_bytes()),
        identity: None,
    });
    RedisClient::build(&RedisSettings::from_config(&config).unwrap(), material).unwrap()
}

#[test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
fn redis_conformance_tls_round_trip() {
    support::with_own_platform_store("redis_conformance_tls_round_trip", async {
        let ca = Ca::new();
        let client = client(&proxy(&ca).await, Some(&ca));
        assert_eq!(client.ping(LIMIT).await, Ok(()));
        let echo: String = redis::cmd("ECHO")
            .arg("over TLS")
            .query_async(&mut client.connection())
            .await
            .unwrap();
        assert_eq!(echo, "over TLS");
    });
}

#[test]
#[ignore = "needs OXBLOOM_TEST_REDIS_URL"]
fn redis_conformance_tls_with_the_wrong_ca_fails() {
    support::with_own_platform_store("redis_conformance_tls_with_the_wrong_ca_fails", async {
        let ca = Ca::new();
        let url = proxy(&ca).await;
        // The same proxy works with the right CA, so only the trust makes the others fail.
        assert_eq!(client(&url, Some(&ca)).ping(LIMIT).await, Ok(()));
        for trust in [Some(&Ca::new()), None] {
            assert_eq!(
                client(&url, trust).ping(LIMIT).await,
                Err(RedisError::Unreachable)
            );
        }

        // With the right CA in the platform store, the store alone is enough. The configured
        // trust replaces it, so the wrong CA still fails.
        let platform_store = std::env::var_os("SSL_CERT_FILE").unwrap();
        std::fs::write(platform_store, &ca.pem).unwrap();
        // `redis` reads the store once per process.
        redis::invalidate_cert_bundle();
        assert_eq!(client(&url, None).ping(LIMIT).await, Ok(()));
        assert_eq!(
            client(&url, Some(&Ca::new())).ping(LIMIT).await,
            Err(RedisError::Unreachable)
        );
    });
}
