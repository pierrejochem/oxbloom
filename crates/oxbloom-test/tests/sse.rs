//! `TestClient` and event streams.
#![cfg(feature = "web")]

use futures_util::stream;
use oxbloom_test::TestClient;
use oxbloom_web::{App, Event, HttpMethod, Route, Sse};

fn app(panics: bool) -> App {
    let route = Route::new(HttpMethod::Get, "/events", move |_| async move {
        Sse::new(stream::unfold(0, move |sent| async move {
            assert!(!(panics && sent == 1), "SECRET");
            let data = ["a", "b"].get(sent)?;
            Some((Event::data(*data), sent + 1))
        }))
    });
    App::new().route(route).expect("a route")
}

#[tokio::test(flavor = "multi_thread")]
async fn the_text_of_an_event_stream_is_the_wire_format() {
    for client in [
        TestClient::in_memory(app(false)),
        TestClient::serve(app(false)).await,
    ] {
        let response = client.get("/events").send().await;
        assert_eq!(response.header("content-type"), Some("text/event-stream"));
        assert_eq!(response.text(), "data: a\n\ndata: b\n\n");
    }
}

#[tokio::test]
#[should_panic(expected = "broke off")]
async fn a_stream_that_panics_fails_the_request() {
    TestClient::in_memory(app(true)).get("/events").send().await;
}
