//! Where a source file fails to parse, and the `cfg` conditions only tests
//! compile.

use super::{parse_rust, test_only};

#[test]
fn a_file_that_does_not_parse_is_named_with_the_line_and_column() {
    // Arrange
    let invalid = "pub struct Limits;\nfn {";

    // Act
    let result = parse_rust(invalid, "crates/a/src/limits.rs");

    // Assert
    let error = result.err().expect("the file does not parse");
    assert!(
        error.starts_with("crates/a/src/limits.rs:2:4: `syn` cannot parse this file:"),
        "{error}"
    );
}

#[test]
fn a_cfg_is_test_only_when_it_is_false_whenever_test_is() {
    // Arrange
    let cases = [
        ("#[cfg(test)]", true),
        ("#[cfg(all(test))]", true),
        ("#[cfg(all(test, unix))]", true),
        ("#[cfg(any(test))]", true),
        ("#[cfg(not(not(test)))]", true),
        ("#[cfg(any())]", true),
        ("#[cfg(not(test))]", false),
        ("#[cfg(any(test, feature = \"x\"))]", false),
        ("#[cfg(all(unix, not(test)))]", false),
        ("#[cfg(all())]", false),
        ("#[cfg(not(test, unix))]", false),
        ("#[cfg(unknown(test))]", false),
        ("#[cfg(feature = \"x\")]", false),
        ("#[cfg]", false),
        ("#[cfg(any(=))]", false),
        ("#[inline]", false),
    ];

    // Act
    let results: Vec<(&str, bool)> = cases
        .iter()
        .map(|(attribute, _)| {
            let item: syn::ItemFn =
                syn::parse_str(&format!("{attribute} fn f() {{}}")).expect("the item parses");

            (*attribute, test_only(&item.attrs))
        })
        .collect();

    // Assert
    assert_eq!(results, cases);
}
