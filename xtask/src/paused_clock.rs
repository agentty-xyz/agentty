//! Finds uses of Tokio's paused test clock in Rust source text.

use proc_macro2::{Delimiter, LexError, TokenStream, TokenTree};

/// Functions of `tokio::time` that exist only with Tokio's `test-util`
/// feature.
const CLOCK_FUNCTIONS: [&str; 3] = ["advance", "pause", "resume"];

/// Runtime option, of `#[tokio::test]` and of the runtime builder, that exists
/// only with Tokio's `test-util` feature.
const PAUSED_RUNTIME: &str = "start_paused";

/// Returns whether `source` starts a paused runtime or names one of the
/// [`CLOCK_FUNCTIONS`] through `tokio::time`, or through `time`, `self::time`,
/// or `super::time` when it imports `tokio::time`.
///
/// It reads tokens, so comments and string literals never match, while code
/// inside macro calls does. It resolves no names beyond that import, which
/// counts for the whole file: a clock function reached through a glob import, a
/// renamed module, or another file's import is not found.
///
/// # Errors
/// Returns an error when `source` is not valid Rust tokens.
pub(crate) fn is_used(source: &str) -> Result<bool, LexError> {
    // Most files name neither, and skipping them keeps the check fast.
    let may_match = source.contains(PAUSED_RUNTIME)
        || CLOCK_FUNCTIONS
            .iter()
            .any(|function| source.contains(function));
    if !may_match {
        return Ok(false);
    }

    let mut paths = Vec::new();
    collect_paths(source.parse()?, &[], &mut paths);
    let imports_module = paths.iter().any(|path| is_module_import(path));

    Ok(paths.iter().any(|path| {
        path.iter().any(|segment| segment == PAUSED_RUNTIME)
            || names_clock_function(path)
            || (imports_module && names_imported_clock_function(path))
    }))
}

/// Appends the segments of every path in `stream` to `paths`, a lone identifier
/// included. A `use` group yields one path per item, each starting with
/// `prefix`, and a renamed item ends with the segment `as`.
fn collect_paths(stream: TokenStream, prefix: &[String], paths: &mut Vec<Vec<String>>) {
    let tokens = stream.into_iter().collect::<Vec<_>>();
    let mut remaining = tokens.as_slice();
    while let Some((token, mut following)) = remaining.split_first() {
        match token {
            TokenTree::Group(group) => collect_paths(group.stream(), &[], paths),
            TokenTree::Ident(ident) => {
                let mut path = prefix.to_vec();
                path.push(ident.to_string());
                while let [first, second, TokenTree::Ident(segment), rest @ ..] = following
                    && is_path_separator(first, second)
                {
                    path.push(segment.to_string());
                    following = rest;
                }
                match following {
                    [first, second, TokenTree::Group(group), rest @ ..]
                        if is_path_separator(first, second)
                            && group.delimiter() == Delimiter::Brace =>
                    {
                        collect_paths(group.stream(), &path, paths);
                        following = rest;
                    }
                    [TokenTree::Ident(keyword), ..] if keyword == "as" => {
                        path.push(keyword.to_string());
                        paths.push(path);
                    }
                    _ => paths.push(path),
                }
            }
            TokenTree::Punct(_) | TokenTree::Literal(_) => {}
        }
        remaining = following;
    }
}

/// Returns whether `path` brings Tokio's module into scope as `time`. Only an
/// import names the module without one of its items.
fn is_module_import(path: &[String]) -> bool {
    let module = match path {
        [module @ .., last] if last == "self" => module,
        _ => path,
    };

    matches!(module, [krate, name] if krate == "tokio" && name == "time")
}

/// Returns whether `path` names a clock function through `tokio::time`.
fn names_clock_function(path: &[String]) -> bool {
    path.windows(3)
        .any(|segments| segments[0] == "tokio" && starts_with_clock_function(&segments[1..]))
}

/// Returns whether `path` names a clock function through a `time` module of
/// this file.
fn names_imported_clock_function(path: &[String]) -> bool {
    let start = path
        .iter()
        .take_while(|segment| matches!(segment.as_str(), "self" | "super"))
        .count();

    starts_with_clock_function(&path[start..])
}

fn starts_with_clock_function(path: &[String]) -> bool {
    matches!(path, [module, function, ..]
        if module == "time" && CLOCK_FUNCTIONS.contains(&function.as_str()))
}

fn is_path_separator(first: &TokenTree, second: &TokenTree) -> bool {
    [first, second]
        .into_iter()
        .all(|token| matches!(token, TokenTree::Punct(punct) if punct.as_char() == ':'))
}

#[cfg(test)]
#[path = "paused_clock_test.rs"]
mod tests;
