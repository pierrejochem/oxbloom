//! Compile checks for `#[derive(Schema)]` and `#[tool]`: each case has exactly one error.

#[test]
fn ui() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/schema/*.rs");
    t.compile_fail("tests/ui/tool/*.rs");
}
