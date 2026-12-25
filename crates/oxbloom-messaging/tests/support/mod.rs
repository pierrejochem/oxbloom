//! A test CA with its TLS servers, and a platform certificate store of the test's own.

use std::process::Command;
use std::sync::Arc;

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::PrivateKeyDer;
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig};
use tokio_rustls::TlsAcceptor;

/// A test CA that signs `localhost` server certificates and client certificates.
pub struct Ca {
    issuer: Issuer<'static, KeyPair>,
    der: rustls::pki_types::CertificateDer<'static>,
    pub pem: String,
}

impl Ca {
    pub fn new() -> Self {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let certificate = params.self_signed(&key).unwrap();
        Self {
            der: certificate.der().clone(),
            pem: certificate.pem(),
            issuer: Issuer::new(params, key),
        }
    }

    fn issue(&self, name: &str) -> (rcgen::Certificate, KeyPair) {
        let key = KeyPair::generate().unwrap();
        let certificate = CertificateParams::new(vec![name.to_string()])
            .unwrap()
            .signed_by(&key, &self.issuer)
            .unwrap();
        (certificate, key)
    }

    /// The PEM of a client certificate and its key.
    #[allow(dead_code)]
    pub fn client_identity(&self) -> (String, String) {
        let (certificate, key) = self.issue("client");
        (certificate.pem(), key.serialize_pem())
    }

    /// A server for `localhost`, which may require a client certificate of this CA.
    pub fn acceptor(&self, client_auth: bool) -> TlsAcceptor {
        let (certificate, key) = self.issue("localhost");
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let builder = ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap();
        let builder = if client_auth {
            let mut roots = RootCertStore::empty();
            roots.add(self.der.clone()).unwrap();
            let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .unwrap();
            builder.with_client_cert_verifier(verifier)
        } else {
            builder.with_no_client_auth()
        };
        let config = builder
            .with_single_cert(
                vec![certificate.der().clone()],
                PrivateKeyDer::Pkcs8(key.serialize_der().into()),
            )
            .unwrap();
        TlsAcceptor::from(Arc::new(config))
    }
}

/// Set in the process that runs the body of a test.
const CHILD: &str = "OXBLOOM_AMQP_TLS_CHILD";

/// Runs `body`, the body of the test named `test`, with `SSL_CERT_FILE` naming a platform
/// certificate store of the test's own, which `body` writes. The store is chosen by the
/// environment, so the test runs itself again in a process of its own.
pub fn with_platform_store(test: &str, body: impl Future<Output = ()>) {
    if std::env::var_os(CHILD).is_some() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        return runtime.block_on(body);
    }
    let name = format!("oxbloom-amqp-{}-{test}.pem", std::process::id());
    let store = std::env::temp_dir().join(name);
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test])
        .env(CHILD, "1")
        .env("SSL_CERT_FILE", &store)
        .env_remove("SSL_CERT_DIR")
        .output();
    // The child did not write it when it failed early; its output then says why.
    let _ = std::fs::remove_file(&store);
    let output = output.unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    // A wrong name would run no test and succeed.
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
