//! Compile errors of `#[amqp_listeners]`, `#[amqp_listener]`, `#[job_handlers]`,
//! `#[job_handler]` and `#[derive(Job)]`.
#![cfg(feature = "amqp")]

#[test]
fn ui() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/*.rs");
}
