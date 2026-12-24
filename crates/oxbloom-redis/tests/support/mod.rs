//! A platform certificate store of the test's own.

use std::process::Command;

/// Set in the process that runs the body of a test.
const CHILD: &str = "OXBLOOM_REDIS_TLS_CHILD";

/// Runs `body`, the body of the test named `test`, with a platform certificate store that holds
/// one unrelated certificate.
///
/// `redis` reads the platform store for every TLS connection, also when the trust is
/// configured, and fails the connection when one file of the store cannot be read. The store
/// is chosen by the environment, so the test runs itself again in a process of its own.
pub fn with_own_platform_store(test: &str, body: impl Future<Output = ()>) {
    if std::env::var_os(CHILD).is_some() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        return runtime.block_on(body);
    }
    let name = format!("oxbloom-redis-{}-{test}.pem", std::process::id());
    let roots = std::env::temp_dir().join(name);
    let generated = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    std::fs::write(&roots, generated.cert.pem()).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--include-ignored"])
        .env(CHILD, "1")
        .env("SSL_CERT_FILE", &roots)
        .env_remove("SSL_CERT_DIR")
        .output();
    std::fs::remove_file(&roots).unwrap();
    let output = output.unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    // A wrong name would run no test and succeed.
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
