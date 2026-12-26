//! Writes the throwaway certificates of the Kafka test broker (`compose.test.yaml`), which
//! `make test-db` creates anew for every run; no key is committed.
//!
//! ```sh
//! cargo run -p oxbloom-messaging --example kafka_certs -- <directory>
//! ```
//!
//! The directory gets `ca.pem`, the CA a client trusts, and `broker.pem`, the broker's private
//! key and its certificate chain for `localhost` and `127.0.0.1`, in the form of a Kafka PEM key
//! store. The broker runs as another user than the one who writes the files, so both are readable
//! by all. They are for tests only.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};

fn main() -> Result<(), Box<dyn Error>> {
    let directory = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or("usage: kafka_certs <directory>")?;
    fs::create_dir_all(&directory)?;

    let ca_key = KeyPair::generate()?;
    let mut ca = CertificateParams::new(Vec::<String>::new())?;
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    // OpenSSL takes a certificate whose subject equals its issuer for self-signed, so the CA and
    // the broker need different names.
    ca.distinguished_name
        .push(DnType::CommonName, "Oxbloom test CA");
    let ca_pem = ca.self_signed(&ca_key)?.pem();
    let issuer = Issuer::new(ca, ca_key);

    let key = KeyPair::generate()?;
    let mut broker = CertificateParams::new(vec!["localhost".into(), "127.0.0.1".into()])?;
    broker
        .distinguished_name
        .push(DnType::CommonName, "localhost");
    let certificate = broker.signed_by(&key, &issuer)?.pem();

    write(&directory.join("ca.pem"), &ca_pem)?;
    let store = format!("{}{certificate}{ca_pem}", key.serialize_pem());
    write(&directory.join("broker.pem"), &store)?;
    Ok(())
}

/// Writes `content`, readable by every user.
fn write(path: &Path, content: &str) -> std::io::Result<()> {
    fs::write(path, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644))?;
    }
    Ok(())
}
