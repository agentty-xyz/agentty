//! Rust source files parsed for their constants, the `cfg` conditions that
//! only tests compile, and syntax written back as text.

use quote::ToTokens;
use syn::punctuated::Punctuated;
use syn::{Attribute, Meta, Token};

/// Parses the Rust source `text` of the file `name`.
///
/// # Errors
/// Returns an error naming the line and column `syn` stopped at.
pub(super) fn parse_rust(text: &str, name: &str) -> Result<syn::File, String> {
    syn::parse_file(text).map_err(|error| {
        // `proc-macro2`'s `span-locations` feature fills in the line and
        // column, which are zero without it.
        let start: proc_macro2::LineColumn = error.span().start();
        format!(
            "{name}:{}:{}: `syn` cannot parse this file: {error}",
            start.line,
            start.column + 1
        )
    })
}

/// Returns whether `attributes` compile the item only for tests: a `cfg`
/// that is false whenever `test` is, as `cfg(test)` or `cfg(all(test, unix))`.
pub(super) fn test_only(attributes: &[Attribute]) -> bool {
    attributes
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg"))
        .filter_map(|attribute| attribute.parse_args::<Meta>().ok())
        .any(|predicate| without_test(&predicate) == Some(false))
}

/// Writes `node` from its tokens, spaced as a reader writes it.
pub(super) fn tokens_text(node: &impl ToTokens) -> String {
    let mut text = node.to_token_stream().to_string();
    for (spaced, written) in [
        (" :: ", "::"),
        (" ,", ","),
        (" : ", ": "),
        ("< ", "<"),
        (" >", ">"),
    ] {
        text = text.replace(spaced, written);
    }

    text
}

/// Returns the value of the `cfg` `predicate` when `test` is false, or
/// `None` when it depends on anything else.
fn without_test(predicate: &Meta) -> Option<bool> {
    let Meta::List(list) = predicate else {
        return predicate.path().is_ident("test").then_some(false);
    };
    let operands: Vec<Option<bool>> = list
        .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
        .ok()?
        .iter()
        .map(without_test)
        .collect();
    if list.path.is_ident("not") {
        return match operands.as_slice() {
            [operand] => operand.map(|value| !value),
            _ => None,
        };
    }
    let (absorbing, all) = if list.path.is_ident("all") {
        (false, true)
    } else if list.path.is_ident("any") {
        (true, false)
    } else {
        return None;
    };
    if operands.contains(&Some(absorbing)) {
        return Some(absorbing);
    }

    operands.iter().all(Option::is_some).then_some(all)
}

#[cfg(test)]
#[path = "rust_source_test.rs"]
mod tests;
