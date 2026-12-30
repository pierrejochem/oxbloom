//! `execute_stream` against hand-written HTTP/1.1 servers on loopback sockets.

#![cfg(feature = "reqwest")]

use std::future::poll_fn;
use std::time::Duration;

use async_trait::async_trait;
use oxbloom_http_client::{
    ByteStream, ClientBuilder, HttpClient, HttpClientError, Request, Response,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::sleep;

const WAIT: Duration = Duration::from_secs(5);

/// Answers one request with a chunked 200 whose chunks are sent through the returned sender;
/// dropping the sender ends the body. The receiver fires when the client closes the connection.
async fn server() -> (String, mpsc::Sender<Vec<u8>>, mpsc::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let (send, mut chunks) = mpsc::channel::<Vec<u8>>(16);
    let (closed, on_close) = mpsc::channel(1);
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        assert!(stream.read(&mut buf).await.unwrap() > 0);
        let head = "HTTP/1.1 200 OK\r\nx-test: yes\r\ntransfer-encoding: chunked\r\n\r\n";
        stream.write_all(head.as_bytes()).await.unwrap();
        loop {
            tokio::select! {
                chunk = chunks.recv() => match chunk {
                    Some(chunk) => {
                        let mut frame = format!("{:x}\r\n", chunk.len()).into_bytes();
                        frame.extend_from_slice(&chunk);
                        frame.extend_from_slice(b"\r\n");
                        if stream.write_all(&frame).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        let _ = stream.write_all(b"0\r\n\r\n").await;
                        return;
                    }
                },
                read = stream.read(&mut buf) => if matches!(read, Ok(0) | Err(_)) {
                    break;
                },
            }
        }
        let _ = closed.send(()).await;
    });
    (url, send, on_close)
}

async fn next(body: &mut ByteStream) -> Option<Result<Vec<u8>, HttpClientError>> {
    let item = tokio::time::timeout(WAIT, poll_fn(|cx| body.as_mut().poll_next(cx)))
        .await
        .expect("the stream makes progress");
    item.map(|item| item.map(|bytes| bytes.to_vec()))
}

#[tokio::test]
async fn the_first_chunk_arrives_before_the_body_ends() {
    let (url, send, _closed) = server().await;
    let client = ClientBuilder::new().build().unwrap();
    let response = client.execute_stream(Request::get(url)).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-test"], "yes");
    let mut body = response.into_body();

    send.send(b"one".to_vec()).await.unwrap();
    assert_eq!(next(&mut body).await, Some(Ok(b"one".to_vec())));
    send.send(b"two".to_vec()).await.unwrap();
    drop(send);
    assert_eq!(next(&mut body).await, Some(Ok(b"two".to_vec())));
    assert_eq!(next(&mut body).await, None);
}

#[tokio::test]
async fn the_request_timeout_does_not_cut_a_long_stream() {
    let (url, send, _closed) = server().await;
    let client = ClientBuilder::new()
        .timeout(Duration::from_millis(200))
        .build()
        .unwrap();
    let request = Request::get(url).idle_timeout(Duration::from_secs(2));
    let mut body = client.execute_stream(request).await.unwrap().into_body();
    tokio::spawn(async move {
        for _ in 0..6 {
            sleep(Duration::from_millis(100)).await;
            send.send(b"x".to_vec()).await.unwrap();
        }
    });
    let mut received = 0;
    while let Some(chunk) = next(&mut body).await {
        received += chunk.unwrap().len();
    }
    assert_eq!(received, 6);
}

#[tokio::test]
async fn headers_that_never_come_are_a_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let client = ClientBuilder::new().build().unwrap();
    let request = Request::get(url).timeout(Duration::from_millis(100));
    assert_eq!(
        client.execute_stream(request).await.unwrap_err(),
        HttpClientError::Timeout
    );
}

#[tokio::test]
async fn a_silent_server_is_a_timeout_after_the_idle_limit() {
    let (url, _send, _closed) = server().await;
    let client = ClientBuilder::new().build().unwrap();
    let request = Request::get(url).idle_timeout(Duration::from_millis(100));
    let mut body = client.execute_stream(request).await.unwrap().into_body();
    assert_eq!(next(&mut body).await, Some(Err(HttpClientError::Timeout)));
    assert_eq!(next(&mut body).await, None);
}

#[tokio::test]
async fn a_slow_reader_is_not_a_timeout() {
    let (url, send, _closed) = server().await;
    let client = ClientBuilder::new().build().unwrap();
    let request = Request::get(url).idle_timeout(Duration::from_millis(200));
    let mut body = client.execute_stream(request).await.unwrap().into_body();
    for chunk in [b"a", b"b"] {
        send.send(chunk.to_vec()).await.unwrap();
        sleep(Duration::from_millis(400)).await;
        assert_eq!(next(&mut body).await, Some(Ok(chunk.to_vec())));
    }
}

#[tokio::test]
async fn a_body_over_the_limit_is_too_large() {
    let (url, send, _closed) = server().await;
    let client = ClientBuilder::new().max_body_bytes(10).build().unwrap();
    let mut body = client
        .execute_stream(Request::get(url))
        .await
        .unwrap()
        .into_body();
    send.send(b"123456".to_vec()).await.unwrap();
    assert_eq!(next(&mut body).await, Some(Ok(b"123456".to_vec())));
    send.send(b"789012".to_vec()).await.unwrap();
    assert_eq!(next(&mut body).await, Some(Err(HttpClientError::TooLarge)));
    assert_eq!(next(&mut body).await, None);
}

#[tokio::test]
async fn dropping_the_stream_closes_the_connection() {
    let (url, send, mut closed) = server().await;
    let client = ClientBuilder::new().build().unwrap();
    let mut body = client
        .execute_stream(Request::get(url))
        .await
        .unwrap()
        .into_body();
    send.send(b"one".to_vec()).await.unwrap();
    assert!(next(&mut body).await.is_some());
    drop(body);
    tokio::time::timeout(WAIT, closed.recv())
        .await
        .expect("the server sees the close");
}

struct Buffered;

#[async_trait]
impl HttpClient for Buffered {
    async fn execute(&self, _: Request) -> Result<Response, HttpClientError> {
        panic!("a stream must never be imitated with `execute`")
    }
}

#[tokio::test]
async fn a_client_without_streaming_says_unsupported() {
    let error = Buffered
        .execute_stream(Request::get("https://api.example.test/"))
        .await
        .unwrap_err();
    assert_eq!(error, HttpClientError::Unsupported);
}
