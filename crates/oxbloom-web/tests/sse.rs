//! Server-sent events.

use std::collections::VecDeque;
use std::future::poll_fn;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_core::Stream;
use http::{HeaderValue, StatusCode};
use oxbloom_web::{
    App, CompressionConfig, CompressionFilter, Event, EventStream, EventStreamError, Filter,
    HttpMethod, IntoResponse, Next, Request, Response, Route, Sse, take_event_stream,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Yields `events`, then ends, stays quiet or panics. Records its drop.
struct Source {
    events: VecDeque<Event>,
    then: Then,
    dropped: Arc<AtomicBool>,
}

#[derive(Clone, Copy, PartialEq)]
enum Then {
    End,
    Quiet,
    Panic,
    /// Is pending once, so that the server writes what it has, then panics.
    PauseThenPanic,
}

impl Source {
    fn new(events: Vec<Event>, then: Then) -> Self {
        Self {
            events: events.into(),
            then,
            dropped: Arc::default(),
        }
    }
}

impl Stream for Source {
    type Item = Event;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Event>> {
        match self.events.pop_front() {
            Some(event) => Poll::Ready(Some(event)),
            None => match self.then {
                Then::End => Poll::Ready(None),
                Then::Quiet => Poll::Pending,
                Then::Panic => panic!("SECRET"),
                Then::PauseThenPanic => {
                    self.then = Then::Panic;
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
            },
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

async fn next(stream: &mut EventStream) -> Option<Result<Bytes, EventStreamError>> {
    poll_fn(|cx| stream.as_mut().poll_next(cx)).await
}

fn stream_of(sse: Sse) -> EventStream {
    take_event_stream(&mut sse.into_response()).expect("a stream")
}

async fn encoded(event: Event) -> String {
    let mut stream = stream_of(Sse::new(Source::new(vec![event], Then::End)));
    let chunk = next(&mut stream)
        .await
        .expect("an event")
        .expect("no error");
    assert_eq!(next(&mut stream).await, None);
    String::from_utf8(chunk.to_vec()).expect("UTF-8")
}

#[test]
fn the_response_is_an_event_stream_with_an_empty_body() {
    let mut res = Sse::new(Source::new(vec![], Then::End)).into_response();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    assert_eq!(res.headers()["cache-control"], "no-cache");
    assert_eq!(res.headers()["x-accel-buffering"], "no");
    assert!(res.body().is_empty());
    assert!(take_event_stream(&mut res).is_some());
    assert!(take_event_stream(&mut res).is_none());
}

#[tokio::test]
async fn a_line_break_in_the_data_cannot_forge_an_event() {
    assert_eq!(
        encoded(Event::data("a\r\nb\rc\n\ndata: x")).await,
        "data: a\ndata: b\ndata: c\ndata: \ndata: data: x\n\n"
    );
    assert_eq!(encoded(Event::data("")).await, "data: \n\n");
    assert_eq!(encoded(Event::comment("a\nb")).await, ": a\n: b\n\n");
}

#[tokio::test]
async fn the_fields_keep_their_order_and_names_lose_line_breaks() {
    let event = Event::data("d")
        .retry(Duration::from_secs(2))
        .id("1\r\n\x002")
        .event("do\nne\r");
    assert_eq!(
        encoded(event).await,
        "event: done\nid: 12\nretry: 2000\ndata: d\n\n"
    );
}

#[test]
fn debug_shows_no_text() {
    let event = Event::data("SECRET").event("SECRET").id("SECRET");
    assert!(!format!("{event:?}").contains("SECRET"));
}

#[tokio::test(start_paused = true)]
async fn a_quiet_stream_sends_a_comment() {
    let mut stream = stream_of(Sse::new(Source::new(vec![], Then::Quiet)));
    let started = tokio::time::Instant::now();
    for seconds in [15, 30] {
        assert_eq!(
            next(&mut stream).await,
            Some(Ok(Bytes::from_static(b":\n\n")))
        );
        assert_eq!(started.elapsed(), Duration::from_secs(seconds));
    }
}

#[tokio::test(start_paused = true)]
async fn the_keep_alive_can_be_turned_off() {
    let source = Source::new(vec![], Then::Quiet);
    let mut stream = stream_of(Sse::new(source).no_keep_alive());
    let wait = tokio::time::timeout(Duration::from_secs(3600), next(&mut stream));
    assert!(wait.await.is_err());
}

#[tokio::test]
async fn a_panic_is_one_error_and_drops_the_source() {
    let source = Source::new(vec![Event::data("a")], Then::Panic);
    let dropped = Arc::clone(&source.dropped);
    let mut stream = stream_of(Sse::new(source));
    assert!(next(&mut stream).await.expect("an event").is_ok());
    let error = next(&mut stream)
        .await
        .expect("the error")
        .expect_err("an error");
    assert_eq!(error.to_string(), "the event stream broke off");
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(next(&mut stream).await, None);
}

fn app_with(route: Route) -> App {
    App::new().route(route).expect("a route")
}

/// A route that answers with one `Sse` whose source records its drop.
fn events_route(method: HttpMethod, status: StatusCode) -> (Route, Arc<AtomicBool>) {
    let source = Source::new(vec![Event::data("a")], Then::End);
    let dropped = Arc::clone(&source.dropped);
    let source = Arc::new(Mutex::new(Some(source)));
    let route = Route::new(method, "/events", move |_| {
        let source = source.lock().unwrap().take().expect("one request");
        async move { (status, Sse::new(source)) }
    });
    (route, dropped)
}

struct SetHeader;

#[async_trait::async_trait]
impl Filter for SetHeader {
    async fn filter(&self, req: Request, next: Next<'_>) -> Response {
        let mut res = next.run(req).await;
        res.headers_mut()
            .insert("x-seen", HeaderValue::from_static("yes"));
        res
    }
}

struct Refuse;

#[async_trait::async_trait]
impl Filter for Refuse {
    async fn filter(&self, req: Request, next: Next<'_>) -> Response {
        drop(next.run(req).await);
        "refused".into_response()
    }
}

#[tokio::test]
async fn head_keeps_the_headers_and_drops_the_stream() {
    for route_method in [HttpMethod::Get, HttpMethod::Head] {
        let (route, dropped) = events_route(route_method, StatusCode::OK);
        let app = app_with(route);
        let mut res = app.handle(Request::new(HttpMethod::Head, "/events")).await;
        assert_eq!(res.headers()["content-type"], "text/event-stream");
        assert!(take_event_stream(&mut res).is_none());
        assert!(dropped.load(Ordering::SeqCst));
    }
}

#[tokio::test]
async fn an_error_status_does_not_replace_the_stream() {
    let (route, _) = events_route(HttpMethod::Get, StatusCode::SERVICE_UNAVAILABLE);
    let app = app_with(route);
    let mut res = app.handle(Request::new(HttpMethod::Get, "/events")).await;
    assert_eq!(res.status(), 503);
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    assert!(res.body().is_empty());
    assert!(take_event_stream(&mut res).is_some());
}

#[tokio::test]
async fn filters_that_keep_the_response_keep_the_stream() {
    let (route, _) = events_route(HttpMethod::Get, StatusCode::OK);
    let app = app_with(route)
        .filter(SetHeader)
        .filter(CompressionFilter::new(CompressionConfig::new().min_size(0)));
    let mut request = Request::new(HttpMethod::Get, "/events");
    request
        .headers
        .insert("accept-encoding", HeaderValue::from_static("gzip"));
    let mut res = app.handle(request).await;
    assert_eq!(res.headers()["x-seen"], "yes");
    assert!(!res.headers().contains_key("content-encoding"));
    assert!(take_event_stream(&mut res).is_some());
}

#[tokio::test]
async fn a_filter_that_returns_another_response_drops_the_stream() {
    let (route, dropped) = events_route(HttpMethod::Get, StatusCode::OK);
    let app = app_with(route).filter(Refuse);
    let res = app.handle(Request::new(HttpMethod::Get, "/events")).await;
    assert_eq!(res.body(), "refused");
    assert!(dropped.load(Ordering::SeqCst));
}

/// Serves `app` until the returned sender fires or is dropped.
async fn serve(app: App) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(async move {
        app.serve(listener, async {
            let _ = stopped.await;
        })
        .await
        .unwrap();
    });
    (addr, stop, server)
}

/// A server with one endpoint that answers with `source`, and a client that asked for it.
async fn open(
    source: Source,
    keep_alive: Duration,
) -> (TcpStream, oneshot::Sender<()>, JoinHandle<()>) {
    let source = Arc::new(Mutex::new(Some(source)));
    let route = Route::new(HttpMethod::Get, "/events", move |_| {
        let source = source.lock().unwrap().take().expect("one request");
        async move { Sse::new(source).keep_alive(keep_alive) }
    });
    let (addr, stop, server) = serve(app_with(route)).await;
    let mut client = TcpStream::connect(addr).await.unwrap();
    client
        .write_all(b"GET /events HTTP/1.1\r\nHost: t\r\n\r\n")
        .await
        .unwrap();
    (client, stop, server)
}

/// Reads until the answer holds `wanted`.
async fn read_until(client: &mut TcpStream, wanted: &str) -> String {
    let mut answer = Vec::new();
    let read = async {
        let mut chunk = [0; 1024];
        while !String::from_utf8_lossy(&answer).contains(wanted) {
            let length = client.read(&mut chunk).await.unwrap();
            assert_ne!(length, 0, "closed early");
            answer.extend_from_slice(&chunk[..length]);
        }
    };
    tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .expect("no answer within 5 seconds");
    String::from_utf8_lossy(&answer).into_owned()
}

/// The rest of the answer, however the connection ends.
async fn read_rest(client: &mut TcpStream) -> String {
    let mut rest = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut rest));
    let _ = read.await.expect("not closed within 5 seconds");
    String::from_utf8_lossy(&rest).into_owned()
}

#[tokio::test]
async fn an_event_arrives_while_the_source_is_open() {
    let source = Source::new(vec![Event::data("a")], Then::Quiet);
    let (mut client, _stop, _server) = open(source, Duration::from_secs(60)).await;
    let answer = read_until(&mut client, "data: a\n\n").await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(
        answer.contains("content-type: text/event-stream"),
        "{answer}"
    );
}

#[tokio::test]
async fn the_source_is_dropped_when_the_client_leaves() {
    let source = Source::new(vec![Event::data("a")], Then::Quiet);
    let dropped = Arc::clone(&source.dropped);
    let (mut client, _stop, _server) = open(source, Duration::from_millis(50)).await;
    read_until(&mut client, "data: a\n\n").await;
    drop(client);
    let gone = async {
        while !dropped.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), gone)
        .await
        .expect("the source was not dropped");
}

#[tokio::test]
async fn shutdown_ends_open_streams() {
    let source = Source::new(vec![Event::data("a")], Then::Quiet);
    let dropped = Arc::clone(&source.dropped);
    let (mut client, stop, server) = open(source, Duration::from_secs(60)).await;
    read_until(&mut client, "data: a\n\n").await;
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("shutdown waited for the stream")
        .unwrap();
    assert!(read_rest(&mut client).await.ends_with("0\r\n\r\n"));
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_panic_breaks_the_answer_off() {
    let source = Source::new(vec![Event::data("a")], Then::PauseThenPanic);
    let (mut client, _stop, _server) = open(source, Duration::from_secs(60)).await;
    let mut answer = read_until(&mut client, "data: a\n\n").await;
    answer.push_str(&read_rest(&mut client).await);
    assert!(!answer.ends_with("0\r\n\r\n"), "{answer}");
    assert!(!answer.contains("SECRET"), "{answer}");
}

/// Sets the length of the body it sees, which for a stream is zero.
struct SetLength;

#[async_trait::async_trait]
impl Filter for SetLength {
    async fn filter(&self, req: Request, next: Next<'_>) -> Response {
        let mut res = next.run(req).await;
        let length = HeaderValue::from(res.body().len());
        res.headers_mut().insert("content-length", length);
        res
    }
}

#[tokio::test]
async fn a_content_length_set_by_a_filter_does_not_cut_the_stream() {
    let (route, _) = events_route(HttpMethod::Get, StatusCode::OK);
    let (addr, _stop, _server) = serve(app_with(route).filter(SetLength)).await;
    let mut client = TcpStream::connect(addr).await.unwrap();
    client
        .write_all(b"GET /events HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let answer = read_rest(&mut client).await;
    assert!(!answer.contains("content-length"), "{answer}");
    assert!(answer.contains("data: "), "{answer}");
}
