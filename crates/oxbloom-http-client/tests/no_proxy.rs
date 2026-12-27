//! `ClientBuilder::no_proxy` ignores the proxy environment variables.
//!
//! The variables are set for a child process of this test binary, so the environment of the
//! running process is never changed.

#![cfg(feature = "reqwest")]

use std::net::TcpListener;
use std::process::Command;

use oxbloom_http_client::{ClientBuilder, HttpClient, HttpClientError, Request};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CHILD: &str = "OXBLOOM_NO_PROXY_CHILD";
const NAME: &str = "no_proxy_reaches_a_loopback_server_despite_http_proxy";

#[test]
fn no_proxy_reaches_a_loopback_server_despite_http_proxy() {
    if std::env::var_os(CHILD).is_some() {
        in_child();
        return;
    }
    // A port that nothing listens on.
    let dead = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let proxy = format!("http://{dead}");
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", NAME, "--nocapture"])
        .env(CHILD, "1");
    // `REQUEST_METHOD` makes reqwest ignore `HTTP_PROXY`, as for a CGI program.
    for name in [
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
        "REQUEST_METHOD",
    ] {
        command.env_remove(name);
    }
    command.env("HTTP_PROXY", &proxy).env("http_proxy", &proxy);
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::main(flavor = "current_thread")]
async fn in_child() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            let _ = stream.shutdown().await;
        }
    });

    // The proxy variables apply even to loopback, so this goes to the dead proxy.
    let proxied = ClientBuilder::new().build().unwrap();
    assert_eq!(
        proxied
            .execute(Request::get(url.clone()))
            .await
            .unwrap_err(),
        HttpClientError::Connect
    );

    let direct = ClientBuilder::new().no_proxy().build().unwrap();
    let response = direct.execute(Request::get(url)).await.unwrap();
    assert_eq!(response.status(), http::StatusCode::OK);
}
