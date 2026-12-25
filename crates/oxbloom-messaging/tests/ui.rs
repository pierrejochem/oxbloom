//! Compile errors of `#[amqp_listeners]` and `#[amqp_listener]`.
#![cfg(feature = "amqp")]

#[test]
fn ui() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/*.rs");
}
