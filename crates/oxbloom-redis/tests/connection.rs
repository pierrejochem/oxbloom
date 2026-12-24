//! `RedisConnection` against a fake server that speaks just enough RESP.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oxbloom_config::Config;
use oxbloom_redis::{RedisClient, RedisConnection, RedisSettings, redis};

#[derive(Default)]
struct Server {
    refuse: AtomicBool,
    connections: AtomicUsize,
    pings: AtomicUsize,
}

/// The name of the next command, or `None` when the peer is gone.
fn command(reader: &mut BufReader<TcpStream>) -> Option<String> {
    let line = |reader: &mut BufReader<TcpStream>| {
        let mut line = String::new();
        (reader.read_line(&mut line).ok()? > 0).then(|| line.trim_end().to_string())
    };
    let parts: usize = line(reader)?.strip_prefix('*')?.parse().ok()?;
    let mut name = None;
    for _ in 0..parts {
        line(reader)?;
        let part = line(reader)?;
        name.get_or_insert(part);
    }
    name
}

/// Refuses `AUTH` and `SELECT` while `refuse` is set, answers `INCR` with `WRONGTYPE` and `EXEC`
/// with `EXECABORT`.
fn serve(server: Arc<Server>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let server = server.clone();
            server.connections.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                while let Some(name) = command(&mut reader) {
                    let refuse = server.refuse.load(Ordering::SeqCst);
                    if name == "PING" {
                        server.pings.fetch_add(1, Ordering::SeqCst);
                    }
                    let reply = match name.as_str() {
                        "AUTH" if refuse => "-WRONGPASS invalid\r\n",
                        "SELECT" if refuse => "-ERR DB index is out of range\r\n",
                        "PING" => "+PONG\r\n",
                        "INCR" => "-WRONGTYPE not a number\r\n",
                        "EXEC" => "-EXECABORT Transaction discarded\r\n",
                        _ => "+OK\r\n",
                    };
                    if stream.write_all(reply.as_bytes()).is_err() {
                        break;
                    }
                }
            });
        }
    });
    port
}

fn connection(url: &str, more: &str) -> RedisConnection {
    let config = Config::from_str(&format!("[redis]\nurl = \"{url}\"\n{more}")).unwrap();
    let settings = RedisSettings::from_config(&config).unwrap();
    RedisClient::build(&settings, None).unwrap().connection()
}

async fn ping(connection: &mut RedisConnection) -> redis::RedisResult<String> {
    redis::cmd("PING").query_async(connection).await
}

async fn recovers_after_a_refusal(url_of: impl Fn(u16) -> String) {
    let server = Arc::new(Server::default());
    server.refuse.store(true, Ordering::SeqCst);
    let mut connection = connection(&url_of(serve(server.clone())), "");
    for _ in 0..3 {
        assert!(ping(&mut connection).await.is_err());
    }
    server.refuse.store(false, Ordering::SeqCst);
    assert_eq!(ping(&mut connection).await.unwrap(), "PONG");
}

#[tokio::test]
async fn a_refused_auth_is_not_kept() {
    recovers_after_a_refusal(|port| format!("redis://app:pw@127.0.0.1:{port}")).await;
}

#[tokio::test]
async fn a_refused_select_is_not_kept() {
    recovers_after_a_refusal(|port| format!("redis://127.0.0.1:{port}/3")).await;
}

#[tokio::test]
async fn concurrent_failures_replace_the_connection_once() {
    let server = Arc::new(Server::default());
    server.refuse.store(true, Ordering::SeqCst);
    let url = format!("redis://app:pw@127.0.0.1:{}", serve(server.clone()));
    let connection = connection(&url, "");
    let calls: Vec<_> = (0..20)
        .map(|_| {
            let mut connection = connection.clone();
            tokio::spawn(async move { ping(&mut connection).await.is_err() })
        })
        .collect();
    for call in calls {
        assert!(call.await.unwrap());
    }
    // One connect and its one retry; the replacement connects only on its first use.
    assert_eq!(server.connections.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_command_error_keeps_the_connection() {
    let server = Arc::new(Server::default());
    let url = format!("redis://app:pw@127.0.0.1:{}", serve(server.clone()));
    let mut connection = connection(&url, "");
    for _ in 0..3 {
        let single: redis::RedisResult<i64> = redis::cmd("INCR")
            .arg("k")
            .query_async(&mut connection)
            .await;
        assert_eq!(single.unwrap_err().code(), Some("WRONGTYPE"));
        let piped: redis::RedisResult<(i64,)> = redis::pipe()
            .cmd("INCR")
            .arg("k")
            .query_async(&mut connection)
            .await;
        assert!(piped.is_err());
    }
    assert_eq!(ping(&mut connection).await.unwrap(), "PONG");
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_transaction_keeps_the_connection() {
    let server = Arc::new(Server::default());
    let url = format!("redis://app:pw@127.0.0.1:{}", serve(server.clone()));
    let mut connection = connection(&url, "");
    let aborted: redis::RedisResult<(i64,)> = redis::pipe()
        .atomic()
        .cmd("INCR")
        .arg("k")
        .query_async(&mut connection)
        .await;
    assert!(aborted.is_err());
    // The failed call was probed, and the answer kept the connection.
    assert_eq!(server.pings.load(Ordering::SeqCst), 1);
    assert_eq!(ping(&mut connection).await.unwrap(), "PONG");
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_silent_server_bounds_a_plain_command() {
    // Never accepted: the kernel completes the handshake and nothing answers.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "redis://127.0.0.1:{}",
        listener.local_addr().unwrap().port()
    );
    let mut connection = connection(&url, "command-timeout = \"200ms\"");
    let start = Instant::now();
    let error = ping(&mut connection).await.unwrap_err();
    assert!(error.is_timeout(), "{error:?}");
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(!format!("{connection:?}").contains("127.0.0.1"));
}
