//! Compile errors of `#[amqp_listeners]`, `#[amqp_listener]`, `#[job_handlers]`,
//! `#[job_handler]` and `#[derive(Job)]`.
#![cfg(feature = "amqp")]

#[test]
fn ui() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/*.rs");
    // The compiler writes the full path of `Listener` once the crate has a second type of that
    // name, so this message is checked with both features only, as CI builds it.
    #[cfg(feature = "kafka")]
    t.compile_fail("tests/ui/with_kafka/*.rs");
}
