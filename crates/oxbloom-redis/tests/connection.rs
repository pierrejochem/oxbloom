//! `RedisConnection` against a fake server that speaks just enough RESP.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oxbloom_config::Config;
use oxbloom_redis::{RedisClient, RedisConnection, RedisError, RedisSettings, redis};

#[derive(Default)]
struct Server {
    refuse: AtomicBool,
    connections: AtomicUsize,
    pings: AtomicUsize,
    /// The first connection answers one command and then reads on without an answer.
    first_goes_silent: AtomicBool,
    /// The answer to `PING` in place of `PONG`.
    ping_error: Mutex<Option<&'static str>>,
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
/// with `EXECABORT`, `GET` with nil and `SLOW` after 300 ms.
fn serve(server: Arc<Server>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let server = server.clone();
            let first = server.connections.fetch_add(1, Ordering::SeqCst) == 0;
            std::thread::spawn(move || {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut commands = 0;
                while let Some(name) = command(&mut reader) {
                    // `CLIENT` belongs to the connect.
                    commands += usize::from(name != "CLIENT");
                    if first && commands > 1 && server.first_goes_silent.load(Ordering::SeqCst) {
                        continue;
                    }
                    if name == "SLOW" {
                        std::thread::sleep(Duration::from_millis(300));
                    }
                    let refuse = server.refuse.load(Ordering::SeqCst);
                    if name == "PING" {
                        server.pings.fetch_add(1, Ordering::SeqCst);
                    }
                    let reply = match name.as_str() {
                        "AUTH" if refuse => "-WRONGPASS invalid\r\n",
                        "SELECT" if refuse => "-ERR DB index is out of range\r\n",
                        "PING" => server.ping_error.lock().unwrap().unwrap_or("+PONG\r\n"),
                        "GET" => "$-1\r\n",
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

/// The first connection answers one `call` and then goes silent. `call` returns whether it was
/// answered. The first timeout replaces nothing. A second one, after a silence longer than both
/// timeouts, does.
async fn recovers_from_silence(more: &str, call: impl AsyncFn(&RedisConnection) -> bool) {
    let server = Arc::new(Server::default());
    server.first_goes_silent.store(true, Ordering::SeqCst);
    let url = format!("redis://127.0.0.1:{}", serve(server.clone()));
    let connection = connection(&url, more);
    assert!(call(&connection).await);
    assert!(!call(&connection).await);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!call(&connection).await, "replaced on the first timeout");
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
    assert!(call(&connection).await, "the silent connection was kept");
    assert_eq!(server.connections.load(Ordering::SeqCst), 2);
}

const SHORT: &str = "connect-timeout = \"200ms\"\ncommand-timeout = \"200ms\"";
/// The connection waits longer than the outer limit of 150 ms, which drops the call.
const OUTER: &str = "connect-timeout = \"200ms\"\ncommand-timeout = \"300ms\"";

#[tokio::test]
async fn a_silent_connection_is_replaced_by_plain_commands() {
    recovers_from_silence(SHORT, async |connection| {
        match ping(&mut connection.clone()).await {
            Ok(_) => true,
            Err(e) => {
                assert!(e.is_timeout(), "{e:?}");
                false
            }
        }
    })
    .await;
}

#[tokio::test]
async fn a_silent_connection_is_replaced_by_pipelines() {
    recovers_from_silence(SHORT, async |connection| {
        redis::pipe()
            .cmd("PING")
            .query_async::<(String,)>(&mut connection.clone())
            .await
            .is_ok()
    })
    .await;
}

#[tokio::test]
async fn a_silent_connection_is_replaced_by_ping() {
    for (more, limit) in [(SHORT, 200), (OUTER, 150)] {
        recovers_from_silence(more, async |connection| {
            match connection.ping(Duration::from_millis(limit)).await {
                Ok(()) => true,
                Err(e) => {
                    assert_eq!(e, RedisError::TimedOut);
                    false
                }
            }
        })
        .await;
    }
}

#[cfg(feature = "session")]
#[tokio::test]
async fn a_silent_connection_is_replaced_by_the_session_store() {
    use oxbloom_redis::RedisSessionStore;
    use oxbloom_security::SessionStore;

    for (more, limit) in [(SHORT, 200), (OUTER, 150)] {
        recovers_from_silence(more, async |connection| {
            let limit = Duration::from_millis(limit);
            let store = RedisSessionStore::new(connection.clone(), "p:", limit);
            store.load("a").await.is_ok()
        })
        .await;
    }
}

#[tokio::test]
async fn concurrent_timeouts_replace_a_silent_connection_once() {
    let server = Arc::new(Server::default());
    server.first_goes_silent.store(true, Ordering::SeqCst);
    let url = format!("redis://127.0.0.1:{}", serve(server.clone()));
    let mut connection = connection(&url, SHORT);
    ping(&mut connection).await.unwrap();
    for answered in [false, false, true] {
        let calls: Vec<_> = (0..20)
            .map(|_| {
                let mut connection = connection.clone();
                tokio::spawn(async move { ping(&mut connection).await.is_ok() })
            })
            .collect();
        for call in calls {
            assert_eq!(call.await.unwrap(), answered);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(server.connections.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_answer_between_timeouts_keeps_the_connection() {
    let server = Arc::new(Server::default());
    let url = format!("redis://127.0.0.1:{}", serve(server.clone()));
    let mut connection = connection(&url, SHORT);
    for _ in 0..3 {
        let slow = redis::cmd("SLOW").exec_async(&mut connection).await;
        assert!(slow.unwrap_err().is_timeout());
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(ping(&mut connection).await.unwrap(), "PONG");
    }
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

/// `PING` is answered with `error`, by `ping` and by the probe after a failed transaction.
async fn keeps_the_connection_with(error: &'static str, expected: Result<(), RedisError>) {
    let server = Arc::new(Server::default());
    *server.ping_error.lock().unwrap() = Some(error);
    let url = format!("redis://127.0.0.1:{}", serve(server.clone()));
    let mut connection = connection(&url, "");
    for _ in 0..3 {
        assert_eq!(connection.ping(Duration::from_secs(2)).await, expected);
        let aborted: redis::RedisResult<(i64,)> = redis::pipe()
            .atomic()
            .cmd("INCR")
            .arg("k")
            .query_async(&mut connection)
            .await;
        assert!(aborted.is_err());
    }
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_user_who_may_not_ping_is_reachable() {
    keeps_the_connection_with("-NOPERM no permission\r\n", Ok(())).await;
}

#[tokio::test]
async fn a_server_that_cannot_persist_keeps_the_connection() {
    let expected = Err(RedisError::Unreachable);
    keeps_the_connection_with("-MISCONF cannot persist\r\n", expected).await;
}
