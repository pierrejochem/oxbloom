//! `HttpClientError::Connect` means that nothing of the request was sent.

#![cfg(feature = "reqwest")]

use std::time::Duration;

use oxbloom_http_client::{ClientBuilder, HttpClient, HttpClientError, Request};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A URL on a loopback port that nothing listens on.
async fn dead_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    drop(listener);
    url
}

/// Reads until the end of the request head.
async fn read_head(stream: &mut TcpStream) {
    let mut data = Vec::new();
    let mut buf = [0u8; 1024];
    while !data.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => data.extend_from_slice(&buf[..n]),
        }
    }
}

/// Serves every request with `answer` (empty: close without answering) and returns the URL.
async fn server(answer: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            read_head(&mut stream).await;
            let _ = stream.write_all(answer.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    url
}

#[tokio::test]
async fn a_refused_connection_is_connect() {
    let client = ClientBuilder::new().build().unwrap();
    let error = client
        .execute(Request::get(dead_url().await))
        .await
        .unwrap_err();
    assert_eq!(error, HttpClientError::Connect);
}

#[tokio::test]
async fn a_closed_connection_after_sending_is_network() {
    let client = ClientBuilder::new().build().unwrap();
    let url = server(String::new()).await;
    let error = client.execute(Request::post(url)).await.unwrap_err();
    assert_eq!(error, HttpClientError::Network);
}

/// The first hop received the request, so the failure to open the second one is not
/// `Connect`.
#[tokio::test]
async fn a_refused_redirect_target_is_not_connect() {
    let target = dead_url().await;
    let url = server(format!(
        "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    ))
    .await;
    let client = ClientBuilder::new()
        .follow_redirects(2)
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let error = client.execute(Request::post(url)).await.unwrap_err();
    assert_eq!(error, HttpClientError::Network);
}

#[test]
fn headers_that_carry_keys_are_sensitive() {
    let mut request = Request::get("https://api.example.test/")
        .header("Authorization", "Bearer t")
        .header("x-api-key", "k")
        .header("accept", "text/plain");
    assert!(request.headers()["authorization"].is_sensitive());
    assert!(request.headers()["x-api-key"].is_sensitive());
    assert!(!request.headers()["accept"].is_sensitive());

    request.set_header("authorization", "Bearer u").unwrap();
    request.set_header("X-Api-Key", "l").unwrap();
    assert!(request.headers()["authorization"].is_sensitive());
    assert!(request.headers()["x-api-key"].is_sensitive());
}

#[cfg(feature = "retry")]
#[tokio::test]
async fn retrying_client_still_retries_a_failed_connection() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use oxbloom_http_client::{Response, RetryingClient};
    use oxbloom_tasks::{Jitter, RetryPolicy};

    /// Fails with `Connect` twice, then answers 200.
    #[derive(Default)]
    struct Flaky(AtomicUsize);

    #[async_trait::async_trait]
    impl HttpClient for Flaky {
        async fn execute(&self, _request: Request) -> Result<Response, HttpClientError> {
            if self.0.fetch_add(1, Ordering::SeqCst) < 2 {
                return Err(HttpClientError::Connect);
            }
            Ok(Response::new(
                http::StatusCode::OK,
                http::HeaderMap::new(),
                Vec::new(),
            ))
        }
    }

    let inner = Arc::new(Flaky::default());
    let policy = RetryPolicy {
        max_attempts: 3,
        initial: Duration::from_millis(1),
        jitter: Jitter::None,
        ..RetryPolicy::default()
    };
    let client = RetryingClient::new(Arc::clone(&inner) as Arc<dyn HttpClient>, policy);
    let response = client
        .execute(Request::get("https://api.example.test/"))
        .await
        .unwrap();
    assert_eq!(response.status(), http::StatusCode::OK);
    assert_eq!(inner.0.load(Ordering::SeqCst), 3);
}
