//! A test CA with its TLS servers, a platform certificate store of the test's own, a TCP proxy
//! that cuts or stalls connections, and unique queue names on the test broker.

// Each test binary uses a part of this module.
#![allow(dead_code)]

use std::pin::Pin;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_core::Stream;
use lapin::options::{
    BasicConsumeOptions, BasicGetOptions, BasicPublishOptions, BasicRejectOptions,
    ExchangeDeleteOptions, QueueDeclareOptions, QueueDeleteOptions,
};
use lapin::types::{AMQPValue, FieldTable};
use lapin::{BasicProperties, Channel, Connection, ConnectionProperties};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;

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

/// The URL of the test broker, from `OXBLOOM_TEST_AMQP_URL`.
pub fn broker_url() -> String {
    std::env::var("OXBLOOM_TEST_AMQP_URL").expect("OXBLOOM_TEST_AMQP_URL is not set")
}

/// A queue name that no other test and no other run uses. It declares nothing.
pub fn unique_queue() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("oxbloom-test-{}-{nanos}-{number}", std::process::id())
}

/// The test's own view of the broker, beside the code under test.
pub struct Broker {
    _connection: Connection,
    channel: Channel,
    queues: Mutex<Vec<String>>,
}

impl Broker {
    pub async fn connect() -> Self {
        let connection = Connection::connect(&broker_url(), ConnectionProperties::default())
            .await
            .unwrap();
        let channel = connection.create_channel().await.unwrap();
        Self {
            _connection: connection,
            channel,
            queues: Mutex::default(),
        }
    }

    /// Declares a queue with a unique name. The broker removes it after a minute without use,
    /// so a failed test leaves nothing behind.
    pub async fn queue(&self) -> String {
        self.queue_with(FieldTable::default()).await
    }

    pub async fn queue_with(&self, mut arguments: FieldTable) -> String {
        let name = unique_queue();
        arguments.insert("x-expires".into(), AMQPValue::LongInt(60_000));
        let options = QueueDeclareOptions {
            durable: true,
            ..QueueDeclareOptions::default()
        };
        self.channel
            .queue_declare(name.as_str().into(), options, arguments)
            .await
            .unwrap();
        self.queues.lock().unwrap().push(name.clone());
        name
    }

    /// Takes the next message of `queue` off it, or `None` when the queue is empty.
    pub async fn get(&self, queue: &str) -> Option<lapin::message::BasicGetMessage> {
        let options = BasicGetOptions { no_ack: true };
        self.channel.basic_get(queue.into(), options).await.unwrap()
    }

    /// A unique queue name for a listener. It declares nothing; `cleanup` deletes the queue
    /// and its dead-letter queue.
    pub fn listener_queue(&self) -> String {
        let name = unique_queue();
        let names = [name.clone(), format!("{name}.dlq")];
        self.queues.lock().unwrap().extend(names);
        name
    }

    /// Lets `cleanup` delete `queue`, which the code under test declares.
    pub fn delete_later(&self, queue: &str) {
        self.queues.lock().unwrap().push(queue.to_string());
    }

    /// The messages that wait on `queue`. It panics when there is no such queue.
    pub async fn message_count(&self, queue: &str) -> u32 {
        let options = QueueDeclareOptions {
            passive: true,
            ..QueueDeclareOptions::default()
        };
        self.channel
            .queue_declare(queue.into(), options, FieldTable::default())
            .await
            .unwrap()
            .message_count()
    }

    /// Declares the durable `queue` again; it panics when it has other arguments.
    pub async fn assert_arguments(&self, queue: &str, arguments: FieldTable) {
        self.declare(queue, arguments).await;
    }

    /// Declares the durable `queue` with exactly these arguments.
    pub async fn declare(&self, queue: &str, arguments: FieldTable) {
        let options = QueueDeclareOptions {
            durable: true,
            ..QueueDeclareOptions::default()
        };
        self.channel
            .queue_declare(queue.into(), options, arguments)
            .await
            .unwrap_or_else(|error| panic!("{queue}: {error}"));
    }

    /// Sends `body` to `queue`, without a confirmation.
    pub async fn publish(&self, queue: &str, body: &[u8], headers: FieldTable) {
        let options = BasicPublishOptions::default();
        let properties = BasicProperties::default().with_headers(headers);
        self.channel
            .basic_publish("".into(), queue.into(), options, body, properties)
            .await
            .unwrap();
    }

    /// Takes the next message of `queue` and puts it back with `basic.reject`. That counts for
    /// the delivery limit, as a lost connection does; `basic.nack` does not on RabbitMQ 4.4.
    pub async fn requeue(&self, queue: &str) {
        let options = BasicRejectOptions { requeue: true };
        eventually(async || {
            let message = self
                .channel
                .basic_get(queue.into(), BasicGetOptions::default())
                .await
                .unwrap()
                .ok_or("the queue is empty")?;
            message.reject(options).await.unwrap();
            Ok::<_, &str>(())
        })
        .await;
    }

    /// Receives the next message of `queue` on a connection of its own and loses that
    /// connection without an acknowledgement.
    pub async fn lose(&self, queue: &str) {
        let proxy = Proxy::start().await;
        let connection = Connection::connect(&proxy.url, ConnectionProperties::default())
            .await
            .unwrap();
        let channel = connection.create_channel().await.unwrap();
        let options = BasicConsumeOptions::default();
        let mut consumer = channel
            .basic_consume(queue.into(), "".into(), options, FieldTable::default())
            .await
            .unwrap();
        let next = std::future::poll_fn(|cx| Pin::new(&mut consumer).poll_next(cx));
        let message = tokio::time::timeout(Duration::from_secs(10), next).await;
        message.expect("nothing arrived").unwrap().unwrap();
        proxy.cut();
    }

    pub async fn delete(&self, queue: &str) {
        self.channel
            .queue_delete(queue.into(), QueueDeleteOptions::default())
            .await
            .unwrap();
    }

    pub async fn delete_exchange(&self, exchange: &str) {
        self.channel
            .exchange_delete(exchange.into(), ExchangeDeleteOptions::default())
            .await
            .unwrap();
    }

    /// Deletes every queue this value declared or named. A missing one is no error.
    pub async fn cleanup(&self) {
        let queues = std::mem::take(&mut *self.queues.lock().unwrap());
        for queue in queues {
            self.delete(&queue).await;
        }
    }
}

/// A TCP proxy in front of the test broker.
pub struct Proxy {
    /// [`broker_url`] with the host and port of the proxy.
    pub url: String,
    links: Arc<Mutex<JoinSet<()>>>,
    stalled: watch::Sender<bool>,
    _accept: JoinSet<()>,
}

impl Proxy {
    pub async fn start() -> Self {
        Self::start_slow(Duration::ZERO).await
    }

    /// A proxy that passes nothing on for the first `delay` of each connection.
    pub async fn start_slow(delay: Duration) -> Self {
        let url = broker_url();
        let after_at = url.rfind('@').map_or("amqp://".len(), |at| at + 1);
        let end = url[after_at..]
            .find('/')
            .map_or(url.len(), |slash| after_at + slash);
        let target = url[after_at..end].to_string();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let url = format!("{}{address}{}", &url[..after_at], &url[end..]);
        let links = Arc::new(Mutex::new(JoinSet::new()));
        let (stalled, gate) = watch::channel(false);
        let mut accept = JoinSet::new();
        let shared = links.clone();
        accept.spawn(async move {
            loop {
                let (client, _) = listener.accept().await.unwrap();
                let server = TcpStream::connect(&target).await.unwrap();
                shared
                    .lock()
                    .unwrap()
                    .spawn(link(client, server, gate.clone(), delay));
            }
        });
        Self {
            url,
            links,
            stalled,
            _accept: accept,
        }
    }

    /// Closes every open connection. Later connections go through.
    pub fn cut(&self) {
        self.links.lock().unwrap().abort_all();
    }

    /// Holds back what the broker sends, or releases it again, in order.
    pub fn stall(&self, stalled: bool) {
        self.stalled.send_replace(stalled);
    }
}

/// Copies both directions of one connection after `delay`; what the broker sends waits while
/// stalled.
async fn link(
    client: TcpStream,
    server: TcpStream,
    mut stalled: watch::Receiver<bool>,
    delay: Duration,
) {
    tokio::time::sleep(delay).await;
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    let up = async {
        let _ = tokio::io::copy(&mut from_client, &mut to_server).await;
    };
    let down = async {
        let mut buffer = [0; 4096];
        while let Ok(read @ 1..) = from_server.read(&mut buffer).await {
            if stalled.wait_for(|stalled| !stalled).await.is_err()
                || to_client.write_all(&buffer[..read]).await.is_err()
            {
                break;
            }
        }
    };
    tokio::select! {
        () = up => {}
        () = down => {}
    }
}

/// Runs `attempt` until it gives `Ok`, for at most ten seconds.
pub async fn eventually<T, E: std::fmt::Debug>(
    mut attempt: impl AsyncFnMut() -> Result<T, E>,
) -> T {
    let end = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        match attempt().await {
            Ok(value) => return value,
            Err(error) if tokio::time::Instant::now() >= end => panic!("still failing: {error:?}"),
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}
