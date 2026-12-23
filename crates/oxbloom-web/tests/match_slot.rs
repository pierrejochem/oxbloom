//! `MatchSlot`: the route pattern the router matched, readable by an outer filter afterwards.

use oxbloom_web::{
    App, Filter, HttpError, HttpMethod, MatchSlot, Next, Request, Response, Route, order,
};

/// Puts a slot into the request, runs the rest of the chain and keeps the slot for the test.
struct Probe(MatchSlot);

#[async_trait::async_trait]
impl Filter for Probe {
    async fn filter(&self, mut req: Request, next: Next<'_>) -> Response {
        req.extensions_mut().insert(self.0.clone());
        next.run(req).await
    }
}

fn app(slot: &MatchSlot) -> App {
    App::new()
        .filter(Probe(slot.clone()))
        .route(Route::new(HttpMethod::Get, "/users/{id}", |_| async {
            "user"
        }))
        .unwrap()
        .route(Route::new(HttpMethod::Get, "/boom/{id}", |_| async {
            if true {
                panic!("handler failed");
            }
            "never"
        }))
        .unwrap()
        .route(Route::new(HttpMethod::Get, "/fail/{id}", |_| async {
            Err::<&'static str, _>(HttpError::new(http::StatusCode::IM_A_TEAPOT))
        }))
        .unwrap()
}

#[tokio::test]
async fn slot_holds_the_pattern_of_the_matched_route() {
    let slot = MatchSlot::new();
    let res = app(&slot)
        .handle(Request::new(HttpMethod::Get, "/users/42"))
        .await;
    assert_eq!(res.status(), 200);
    assert_eq!(slot.get().as_deref(), Some("/users/{id}"));
}

#[tokio::test]
async fn slot_is_empty_for_an_unmatched_path() {
    let slot = MatchSlot::new();
    let res = app(&slot)
        .handle(Request::new(HttpMethod::Get, "/nowhere/at/all"))
        .await;
    assert_eq!(res.status(), 404);
    assert_eq!(slot.get(), None);
}

#[tokio::test]
async fn slot_is_filled_for_a_method_that_does_not_match() {
    let slot = MatchSlot::new();
    let res = app(&slot)
        .handle(Request::new(HttpMethod::Post, "/users/42"))
        .await;
    assert_eq!(res.status(), 405);
    assert_eq!(slot.get().as_deref(), Some("/users/{id}"));
}

#[tokio::test]
async fn slot_survives_a_panicking_handler_and_an_error_response() {
    let slot = MatchSlot::new();
    let res = app(&slot)
        .handle(Request::new(HttpMethod::Get, "/boom/1"))
        .await;
    assert_eq!(res.status(), 500);
    assert_eq!(slot.get().as_deref(), Some("/boom/{id}"));

    let slot = MatchSlot::new();
    let res = app(&slot)
        .handle(Request::new(HttpMethod::Get, "/fail/1"))
        .await;
    assert_eq!(res.status(), 418);
    assert_eq!(slot.get().as_deref(), Some("/fail/{id}"));
}

#[tokio::test]
async fn requests_without_a_slot_behave_as_before() {
    let app = App::new()
        .route(Route::new(HttpMethod::Get, "/users/{id}", |_| async {
            "user"
        }))
        .unwrap();
    let res = app.handle(Request::new(HttpMethod::Get, "/users/42")).await;
    assert_eq!(res.status(), 200);
}

#[test]
fn order_metrics_is_below_request_log() {
    assert_eq!(order::METRICS, -500);
    const { assert!(order::METRICS < order::REQUEST_LOG) };
}
