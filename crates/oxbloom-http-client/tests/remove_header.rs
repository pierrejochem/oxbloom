//! `Request::remove_header`: which headers it removes and what it reports.

use oxbloom_http_client::Request;

#[test]
fn a_set_header_is_removed_whatever_the_case_of_the_name() {
    let mut request = Request::get("https://api.example.test/").header("TraceState", "a=b");
    assert!(request.remove_header("TRACESTATE"));
    assert!(request.headers().is_empty());
    assert!(
        !request.remove_header("tracestate"),
        "a second removal finds nothing"
    );
}

#[test]
fn only_the_named_header_is_removed() {
    let mut request = Request::get("https://api.example.test/")
        .header("accept", "text/plain")
        .header("x-keep", "1");
    assert!(request.remove_header("accept"));
    assert_eq!(request.headers().len(), 1);
    assert_eq!(request.headers()["x-keep"], "1");
}

#[test]
fn a_missing_header_and_an_invalid_name_remove_nothing() {
    let mut request = Request::get("https://api.example.test/").header("accept", "text/plain");
    assert!(!request.remove_header("x-missing"));
    assert!(!request.remove_header("bad name"));
    assert!(!request.remove_header(""));
    assert_eq!(request.headers().len(), 1);
    assert!(
        request.validate().is_ok(),
        "removing never marks the request invalid"
    );
}
