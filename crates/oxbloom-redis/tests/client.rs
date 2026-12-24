//! Building the client and `ping` against local listeners; no Redis server is needed.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use oxbloom_config::Config;
use oxbloom_redis::{RedisClient, RedisError, RedisSettings, TlsMaterial};

fn settings(url: &str) -> RedisSettings {
    let config = Config::from_str(&format!("[redis]\nurl = \"{url}\"")).unwrap();
    RedisSettings::from_config(&config).unwrap()
}

fn refused(url: &str, tls: Option<TlsMaterial>) -> RedisError {
    let error = RedisClient::build(&settings(url), tls).unwrap_err();
    for text in [error.to_string(), format!("{error:?}")] {
        assert!(
            !text.contains("hunter2") && !text.contains("secret-host"),
            "{text}"
        );
    }
    error
}

#[tokio::test]
async fn bad_url_is_url_error_without_text() {
    for url in [
        "secret-host:6379",
        "http://user:hunter2@secret-host",
        "redis+unix:///tmp/secret-host.sock",
        "redis://user:hunter2@secret-host:notaport",
        "redis://user:hunter2@secret-host/notadb",
        "rediss://user:hunter2@secret-host/#other",
    ] {
        assert_eq!(refused(url, None), RedisError::Url, "{url}");
    }
}

#[tokio::test]
async fn encoded_password_is_accepted() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sent, received) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0; 1024];
        let read = stream.read(&mut buffer).unwrap();
        sent.send(String::from_utf8_lossy(&buffer[..read]).into_owned())
            .unwrap();
        let _ = stream.write_all(b"-ERR no\r\n");
    });
    let url = format!("redis://app:p%40ss%3Aw%2Frd%23%3F%25@127.0.0.1:{port}");
    let client = RedisClient::build(&settings(&url), None).unwrap();
    assert!(client.ping(Duration::from_millis(500)).await.is_err());
    let handshake = received.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(handshake.contains("\r\np@ss:w/rd#?%\r\n"), "{handshake:?}");
}

#[tokio::test]
async fn insecure_fragment_is_refused() {
    assert_eq!(
        refused("rediss://h/#insecure", None),
        RedisError::InsecureTls
    );
}

#[tokio::test]
async fn bundle_with_redis_scheme_is_refused() {
    let material = Some(TlsMaterial::default());
    assert_eq!(
        refused("redis://secret-host", material),
        RedisError::BundleWithoutTls
    );
    let mut named = settings("redis://secret-host");
    named.ssl_bundle = Some("cache".to_string());
    assert_eq!(
        RedisClient::build(&named, None).unwrap_err(),
        RedisError::BundleWithoutTls
    );
}

#[tokio::test]
async fn named_bundle_without_material_is_a_tls_error() {
    let mut named = settings("rediss://secret-host");
    named.ssl_bundle = Some("cache".to_string());
    assert_eq!(
        RedisClient::build(&named, None).unwrap_err(),
        RedisError::Tls
    );
}

#[tokio::test]
async fn unusable_material_is_a_tls_error() {
    let material = TlsMaterial {
        trust_pem: Some(b"-----BEGIN CERTIFICATE-----\nnot base64 !\n".to_vec()),
        identity: None,
    };
    assert_eq!(
        refused("rediss://secret-host", Some(material)),
        RedisError::Tls
    );
}

#[tokio::test]
async fn trust_without_a_certificate_is_a_tls_error() {
    let (chain, key) = {
        let generated = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        (generated.cert.pem(), generated.signing_key.serialize_pem())
    };
    assert!(chain.starts_with("-----BEGIN CERTIFICATE-----"));
    for pem in ["", "not PEM at all", key.as_str()] {
        let material = TlsMaterial {
            trust_pem: Some(pem.as_bytes().to_vec()),
            identity: None,
        };
        assert_eq!(
            refused("rediss://secret-host", Some(material)),
            RedisError::Tls
        );
    }
}

#[tokio::test]
async fn rediss_builds_with_and_without_material() {
    let url = settings("rediss://localhost");
    assert!(RedisClient::build(&url, None).is_ok());
    assert!(RedisClient::build(&url, Some(TlsMaterial::default())).is_ok());
}

/// `redis` fails every TLS connection when one certificate of the platform store cannot be
/// read, so the test runs itself again with a platform store of its own: `SSL_CERT_FILE`.
#[test]
fn rediss_starts_a_tls_handshake() {
    let roots = std::env::temp_dir().join(format!("oxbloom-redis-{}.pem", std::process::id()));
    let generated = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    std::fs::write(&roots, generated.cert.pem()).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tls_handshake_child", "--ignored"])
        .env("SSL_CERT_FILE", &roots)
        .env_remove("SSL_CERT_DIR")
        .status()
        .unwrap();
    std::fs::remove_file(&roots).unwrap();
    assert!(status.success());
}

#[tokio::test]
#[ignore = "run by `rediss_starts_a_tls_handshake`"]
async fn tls_handshake_child() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sent, received) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut first = [0; 1];
        stream.read_exact(&mut first).unwrap();
        sent.send(first[0]).unwrap();
    });
    let url = settings(&format!("rediss://127.0.0.1:{port}"));
    let client = RedisClient::build(&url, None).unwrap();
    assert!(client.ping(Duration::from_millis(500)).await.is_err());
    // 22 is the TLS record type of a handshake.
    assert_eq!(received.recv_timeout(Duration::from_secs(1)), Ok(22));
}

#[test]
fn build_outside_a_runtime_is_an_error() {
    assert_eq!(
        refused("redis://secret-host", None),
        RedisError::Unreachable
    );
}

#[tokio::test]
async fn debug_hides_the_url() {
    let url = settings("redis://user:hunter2@secret-host");
    let client = RedisClient::build(&url, None).unwrap();
    let debug = format!("{client:?}");
    assert!(!debug.contains("hunter2") && !debug.contains("secret-host"));
    assert_eq!(client.command_timeout(), Duration::from_secs(2));
    let material = TlsMaterial {
        trust_pem: Some(b"hunter2".to_vec()),
        identity: Some((b"hunter2".to_vec(), b"hunter2".to_vec())),
    };
    assert!(!format!("{material:?}").contains("104, 117"));
}

#[tokio::test]
async fn ping_of_closed_port_fails_within_limit() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let url = settings(&format!("redis://127.0.0.1:{port}"));
    let client = RedisClient::build(&url, None).unwrap();
    let limit = Duration::from_secs(1);
    let start = Instant::now();
    assert_eq!(client.ping(limit).await, Err(RedisError::Unreachable));
    assert!(start.elapsed() < 2 * limit);
}

#[tokio::test]
async fn ping_of_silent_server_times_out() {
    // Never accepted: the kernel completes the handshake and nothing answers.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = settings(&format!("redis://127.0.0.1:{port}"));
    let client = RedisClient::build(&url, None).unwrap();
    let limit = Duration::from_millis(300);
    let start = Instant::now();
    assert_eq!(client.ping(limit).await, Err(RedisError::TimedOut));
    assert!(start.elapsed() < 2 * limit);
}
