//! Validated JSON bodies: `Request::json_valid` and the 422 problem built from
//! `ValidationErrors`.

use std::collections::BTreeMap;

use http::{HeaderValue, header};
use oxbloom_validation::{CustomError, Validate, Validator};
use oxbloom_web::{App, HttpError, HttpMethod, Json, Request, Response, Route};
use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Serialize, Deserialize, Validate)]
struct Item {
    #[validate(length(min = 1, max = 20))]
    name: String,
    #[validate(range(min = 1, max = 10))]
    count: u8,
}

#[derive(Debug, Serialize, Deserialize, Validate)]
struct Items {
    #[validate(nested)]
    items: Vec<Item>,
}

fn post(path: &str, content_type: Option<&str>, body: &str) -> Request {
    let mut req = Request::new(HttpMethod::Post, path);
    if let Some(ct) = content_type {
        req.headers
            .insert(header::CONTENT_TYPE, HeaderValue::from_str(ct).unwrap());
    }
    req.body = body.to_owned().into();
    req
}

fn app() -> App {
    App::new()
        .route(Route::new(HttpMethod::Post, "/items", |req| async move {
            let item: Item = req.json_valid()?;
            Ok::<_, HttpError>(Json(item))
        }))
        .unwrap()
        .route(Route::new(HttpMethod::Post, "/plain", |req| async move {
            let item: Item = req.json()?;
            Ok::<_, HttpError>(Json(item))
        }))
        .unwrap()
        .route(Route::new(HttpMethod::Post, "/manual", |req| async move {
            let item: Item = req.json()?;
            item.validate().map_err(HttpError::from)?;
            Ok::<_, HttpError>(Json(item))
        }))
        .unwrap()
        .route(Route::new(HttpMethod::Post, "/list", |req| async move {
            let items: Items = req.json_valid()?;
            Ok::<_, HttpError>(Json(items))
        }))
        .unwrap()
}

async fn send(path: &str, content_type: Option<&str>, body: &str) -> Response {
    app().handle(post(path, content_type, body)).await
}

async fn send_json(path: &str, body: &str) -> Response {
    send(path, Some("application/json"), body).await
}

fn text(res: &Response) -> &str {
    std::str::from_utf8(res.body()).unwrap()
}

fn parse(res: &Response) -> serde_json::Value {
    serde_json::from_slice(res.body()).expect("valid json")
}

fn items_body(n: usize) -> String {
    let items: Vec<Item> = (0..n)
        .map(|_| Item {
            name: "ok".into(),
            count: 0,
        })
        .collect();
    serde_json::to_string(&Items { items }).unwrap()
}

#[tokio::test]
async fn valid_body_is_returned() {
    let res = send_json("/items", r#"{"name":"tea","count":3}"#).await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "application/json");
    assert_eq!(text(&res), r#"{"name":"tea","count":3}"#);
}

#[tokio::test]
async fn wrong_content_type_is_415_like_json() {
    for ct in [None, Some("text/plain")] {
        let valid = send("/items", ct, r#"{"name":"","count":0}"#).await;
        let plain = send("/plain", ct, r#"{"name":"","count":0}"#).await;
        assert_eq!(valid.status(), 415);
        assert_eq!(valid.headers(), plain.headers());
        assert_eq!(
            text(&valid).replace("/items", "/plain"),
            text(&plain),
            "{ct:?}"
        );
    }
}

#[tokio::test]
async fn invalid_json_is_400_like_json() {
    for body in ["", "nope", "{", r#"{"name":5,"count":0}"#, r#"{"name":""}"#] {
        let valid = send_json("/items", body).await;
        let plain = send_json("/plain", body).await;
        assert_eq!(valid.status(), 400, "{body}");
        assert_eq!(valid.headers(), plain.headers());
        assert_eq!(text(&valid).replace("/items", "/plain"), text(&plain));
        assert!(!text(&valid).contains("errors"));
    }
}

#[tokio::test]
async fn invalid_body_is_422_with_the_exact_problem() {
    let res = send_json("/items", r#"{"name":"","count":0}"#).await;
    assert_eq!(res.status(), 422);
    assert_eq!(
        res.headers()[header::CONTENT_TYPE],
        "application/problem+json"
    );
    assert_eq!(
        text(&res),
        concat!(
            r#"{"type":"about:blank","title":"Unprocessable Entity","status":422,"#,
            r#""detail":"request body failed validation","instance":"/items","#,
            r#""errors":[{"field":"name","code":"length","#,
            r#""message":"must have at least 1 and at most 20 characters"},"#,
            r#"{"field":"count","code":"range","message":"must be between 1 and 10"}]}"#
        )
    );
}

#[tokio::test]
async fn json_valid_caps_reported_errors_at_100() {
    let res = send_json("/list", &items_body(150)).await;
    assert_eq!(res.status(), 422);
    let v = parse(&res);
    let errors = v["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 100);
    assert_eq!(errors[0]["field"], "items[0].count");
    assert_eq!(errors[99]["field"], "items[99].count");
    assert_eq!(v["truncated"], true);
    assert!(text(&res).ends_with(r#"],"truncated":true}"#));
}

#[tokio::test]
async fn exactly_100_errors_are_not_truncated() {
    let res = send_json("/list", &items_body(100)).await;
    assert_eq!(res.status(), 422);
    let v = parse(&res);
    assert_eq!(v["errors"].as_array().unwrap().len(), 100);
    assert!(v.get("truncated").is_none());
    assert!(!text(&res).contains("truncated"));
}

#[tokio::test]
async fn from_validation_errors_builds_the_same_422() {
    for body in [r#"{"name":"","count":0}"#, r#"{"name":"tea","count":11}"#] {
        let valid = send_json("/items", body).await;
        let manual = send_json("/manual", body).await;
        assert_eq!(manual.status(), 422);
        assert_eq!(valid.headers(), manual.headers());
        assert_eq!(text(&valid).replace("/items", "/manual"), text(&manual));
    }
}

#[test]
fn from_validation_errors_sets_status_detail_and_errors() {
    use oxbloom_web::{ErrorAttributes, ErrorValue, IntoResponse};

    let errors = Item {
        name: "tea".into(),
        count: 0,
    }
    .validate()
    .unwrap_err();
    let res = HttpError::from(errors).into_response();
    assert_eq!(res.status(), 422);
    let attrs = res.extensions().get::<ErrorAttributes>().unwrap();
    assert_eq!(attrs.title, None);
    assert_eq!(attrs.type_uri, None);
    assert_eq!(
        attrs.detail.as_deref(),
        Some("request body failed validation")
    );
    assert_eq!(
        attrs.extensions,
        vec![(
            "errors".to_owned(),
            ErrorValue::List(vec![ErrorValue::Map(vec![
                ("field".to_owned(), "count".into()),
                ("code".to_owned(), "range".into()),
                ("message".to_owned(), "must be between 1 and 10".into()),
            ])])
        )]
    );
}

const MARKER: &str = "MARKERzq";

#[derive(Deserialize, Validate)]
struct Child {
    #[validate(length(max = 2))]
    note: String,
}

#[derive(Deserialize, Validate)]
struct Secretive {
    #[validate(length(max = 3))]
    name: String,
    #[validate(range(min = 1, max = 10))]
    count: i64,
    #[validate(email)]
    email: String,
    #[validate(pattern = "[a-z]{1,3}")]
    code: String,
    #[validate(length(max = 1))]
    tags: Vec<String>,
    #[validate(nested)]
    by_key: BTreeMap<String, Child>,
}

#[tokio::test]
async fn json_valid_422_body_has_no_value() {
    let app = App::new()
        .route(Route::new(HttpMethod::Post, "/s", |req| async move {
            let _: Secretive = req.json_valid()?;
            Ok::<_, HttpError>("ok")
        }))
        .unwrap();
    let body = serde_json::json!({
        "name": format!("{MARKER}name"),
        "count": 987_654_321,
        "email": format!("{MARKER}@"),
        "code": format!("{MARKER}code"),
        "tags": [format!("{MARKER}t1"), format!("{MARKER}t2")],
        "by_key": { format!("{MARKER}key"): { "note": format!("{MARKER}note") } },
    })
    .to_string();
    let res = app
        .handle(post("/s", Some("application/json"), &body))
        .await;
    assert_eq!(res.status(), 422);
    let t = text(&res);
    let v = parse(&res);
    let fields: Vec<&str> = v["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["field"].as_str().unwrap())
        .collect();
    assert_eq!(
        fields,
        ["name", "count", "email", "code", "tags", "by_key[0].note"]
    );
    for needle in [MARKER, "987654321", "987_654_321", "12", "16"] {
        assert!(!t.contains(needle), "{needle} in {t}");
    }
}

#[derive(Debug, Deserialize, Validate)]
struct Renamed {
    #[serde(rename = "a\"b")]
    #[validate(length(min = 1))]
    quote: String,
    #[serde(rename = "c\\d")]
    #[validate(length(min = 1))]
    backslash: String,
    #[serde(rename = "e\u{1}f")]
    #[validate(length(min = 1))]
    control: String,
    #[serde(rename = "g\u{2028}h")]
    #[validate(length(min = 1))]
    separator: String,
    #[serde(rename = "ü漢")]
    #[validate(length(min = 1))]
    wide: String,
    #[serde(rename = "x.y[0]")]
    #[validate(length(min = 1))]
    path_like: String,
}

#[tokio::test]
async fn problem_body_is_valid_json_for_any_field_name() {
    let names = ["a\"b", "c\\d", "e\u{1}f", "g\u{2028}h", "ü漢", "x.y[0]"];
    let app = App::new()
        .route(Route::new(HttpMethod::Post, "/r", |req| async move {
            let _: Renamed = req.json_valid()?;
            Ok::<_, HttpError>("ok")
        }))
        .unwrap();
    let body: serde_json::Map<String, serde_json::Value> = names
        .iter()
        .map(|n| ((*n).to_owned(), serde_json::Value::from("")))
        .collect();
    let body = serde_json::Value::Object(body).to_string();
    let res = app
        .handle(post("/r", Some("application/json"), &body))
        .await;
    assert_eq!(res.status(), 422);
    assert!(!text(&res).chars().any(|c| (c as u32) < 0x20));
    let v = parse(&res);
    let fields: Vec<&str> = v["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["field"].as_str().unwrap())
        .collect();
    assert_eq!(fields, names);
}

fn whole(_: &Window) -> Result<(), CustomError> {
    Err(CustomError::with_code(
        "order",
        "start must come before end",
    ))
}

#[derive(Deserialize, Validate)]
#[validate(custom = "whole")]
struct Window {
    start: u32,
    end: u32,
}

#[tokio::test]
async fn container_error_has_an_empty_field() {
    let app = App::new()
        .route(Route::new(HttpMethod::Post, "/w", |req| async move {
            let w: Window = req.json_valid()?;
            Ok::<_, HttpError>(format!("{}", w.end - w.start))
        }))
        .unwrap();
    let res = app
        .handle(post(
            "/w",
            Some("application/json"),
            r#"{"start":5,"end":9}"#,
        ))
        .await;
    assert_eq!(res.status(), 422);
    assert!(text(&res).ends_with(
        r#""errors":[{"field":"","code":"order","message":"start must come before end"}]}"#
    ));
}

/// A hand-written impl that records more errors than the limit, each at a path far longer than
/// `max_path_bytes` and made of characters that escape to six bytes each.
struct Hostile;

const LONG: &str = concat!(
    "\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}",
    "\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}",
);

impl Validate for Hostile {
    fn validate_into(&self, v: &mut Validator<'_>) {
        for _ in 0..1_000 {
            v.field(LONG, |v| {
                v.field(LONG, |v| {
                    v.field(LONG, |v| {
                        v.field(LONG, |v| {
                            v.field(LONG, |v| {
                                v.field(LONG, |v| {
                                    v.field(LONG, |v| {
                                        v.field(LONG, |v| {
                                            v.field(LONG, |v| {
                                                v.error(CustomError::new("is hostile"));
                                            });
                                        });
                                    });
                                });
                            });
                        });
                    });
                });
            });
        }
    }
}

#[test]
fn hostile_errors_render_in_bounded_size() {
    use oxbloom_web::{ErrorRenderer, IntoResponse, ProblemRenderer, RequestInfo};

    let errors = Hostile.validate().unwrap_err();
    assert_eq!(errors.len(), 100);
    assert!(errors.is_truncated());
    let res = HttpError::from(errors).into_response();
    let attrs = res
        .extensions()
        .get::<oxbloom_web::ErrorAttributes>()
        .unwrap();
    let info = RequestInfo {
        method: HttpMethod::Post,
        path: "/h".into(),
    };
    let rendered = ProblemRenderer::new(false).render(attrs, &info);
    let v = parse(&rendered);
    assert_eq!(v["errors"].as_array().unwrap().len(), 100);
    assert_eq!(v["truncated"], true);
    for e in v["errors"].as_array().unwrap() {
        assert!(e["field"].as_str().unwrap().len() <= 256);
    }
    // 100 entries of at most 256 path bytes, each escaped to at most 6 bytes, plus the members.
    assert!(
        rendered.body().len() < 100 * (256 * 6 + 128) + 512,
        "{}",
        rendered.body().len()
    );
}
