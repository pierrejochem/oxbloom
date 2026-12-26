//! Compile errors of `#[amqp_listeners]`, `#[amqp_listener]`, `#[job_handlers]`,
//! `#[job_handler]`, `#[derive(Job)]`, `#[kafka_listeners]` and `#[kafka_listener]`.
#![cfg(any(feature = "amqp", feature = "kafka"))]

#[test]
fn ui() {
    let t = trybuild::TestCases::new();
    #[cfg(feature = "amqp")]
    t.compile_fail("tests/ui/*.rs");
    #[cfg(feature = "kafka")]
    t.compile_fail("tests/ui/kafka/*.rs");
    // The compiler writes the full path of `Listener` once the crate has a second type of that
    // name, so this message is checked with both features only, as CI builds it.
    #[cfg(all(feature = "amqp", feature = "kafka"))]
    t.compile_fail("tests/ui/with_kafka/*.rs");
}
