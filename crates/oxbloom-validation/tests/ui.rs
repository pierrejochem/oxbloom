//! Compile checks for `#[derive(Validate)]`: each case has exactly one error.

#[test]
fn ui() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/validate/*.rs");
}
