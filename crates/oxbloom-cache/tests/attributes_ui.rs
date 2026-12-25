//! Compile errors of `#[cacheable]` and `#[cache_evict]`, also with `#[method_security]`.

#[test]
fn ui() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/*.rs");
}
