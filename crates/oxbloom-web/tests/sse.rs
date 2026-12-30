//! Server-sent events.

use std::collections::VecDeque;
use std::future::poll_fn;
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

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Event>> {
        match self.events.pop_front() {
            Some(event) => Poll::Ready(Some(event)),
            None => match self.then {
                Then::End => Poll::Ready(None),
                Then::Quiet => Poll::Pending,
                Then::Panic => panic!("SECRET"),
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
