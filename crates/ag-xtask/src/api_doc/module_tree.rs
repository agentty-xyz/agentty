//! The module tree of a crate: the files its `mod` declarations reach from
//! its roots, as the compiler finds them, and the `cfg` conditions that only
//! tests compile.

use std::collections::BTreeSet;

use syn::punctuated::Punctuated;
use syn::{Attribute, Expr, ExprLit, Item, Lit, Meta, Token};

/// One file of a crate's module tree.
pub(crate) struct ModuleFile {
    /// Path of the file relative to the repository root.
    pub(crate) name: String,
    /// The parsed file.
    pub(crate) file: syn::File,
}

/// A file waiting to be read, and whether it resolves child modules as a
/// `mod.rs` file does: from its own directory.
struct Pending {
    name: String,
    mod_rs: bool,
}

/// Returns the files of the crate whose sources are in `src`, a directory
/// relative to the repository root, reached through `mod` declarations from
/// `src/lib.rs`, `src/main.rs`, and each binary under `src/bin/`, in the
/// order they are reached. A module only tests compile is left out, and so
/// is a `#[path]` module outside `src`.
///
/// `listed` holds every Rust file under `src`, and `read` returns the text
/// of one of them.
///
/// # Errors
/// Returns an error for a file that cannot be read or parsed, with the line
/// and column `syn` stopped at, and for a `mod` declaration whose file does
/// not exist.
pub(crate) fn module_files(
    src: &str,
    listed: &BTreeSet<String>,
    read: &mut dyn FnMut(&str) -> Result<String, String>,
) -> Result<Vec<ModuleFile>, String> {
    let binaries = format!("{src}/bin/");
    let mut pending: Vec<Pending> = listed
        .iter()
        .filter(|name| {
            let binary = name.strip_prefix(&binaries).is_some_and(|rest| {
                !rest.contains('/')
                    || rest
                        .split_once('/')
                        .is_some_and(|(_, file)| file == "main.rs")
            });

            binary || **name == format!("{src}/lib.rs") || **name == format!("{src}/main.rs")
        })
        .map(|name| Pending {
            name: name.clone(),
            mod_rs: true,
        })
        .collect();
    pending.reverse();
    let mut reached = BTreeSet::new();
    let mut files = Vec::new();
    while let Some(Pending { name, mod_rs }) = pending.pop() {
        if !reached.insert(name.clone()) {
            continue;
        }
        let file = parse_rust(&read(&name)?, &name)?;
        let mut children = Vec::new();
        declarations(&name, mod_rs, &file.items, &[], src, listed, &mut children)?;
        pending.extend(children.into_iter().rev());
        files.push(ModuleFile { name, file });
    }

    Ok(files)
}

/// Adds to `children` the file of each `mod` declaration among `items`,
/// which sit in the inline modules `inline` of the file `name`, leaving out
/// modules only tests compile.
fn declarations(
    name: &str,
    mod_rs: bool,
    items: &[Item],
    inline: &[String],
    src: &str,
    listed: &BTreeSet<String>,
    children: &mut Vec<Pending>,
) -> Result<(), String> {
    let (directory, file) = name.rsplit_once('/').unwrap_or(("", name));
    let stem = file.trim_end_matches(".rs");
    let own = if mod_rs {
        directory.to_string()
    } else {
        format!("{directory}/{stem}")
    };
    for item in items {
        let Item::Mod(module) = item else {
            continue;
        };
        if test_only(&module.attrs) {
            continue;
        }
        let mut nested = inline.to_vec();
        nested.push(module.ident.to_string());
        if let Some((_, items)) = &module.content {
            declarations(name, mod_rs, items, &nested, src, listed, children)?;
            continue;
        }
        let base = [own.clone()]
            .into_iter()
            .chain(inline.iter().cloned())
            .collect::<Vec<_>>()
            .join("/");
        let candidates = match path_attribute(&module.attrs) {
            Some(path) if inline.is_empty() => vec![(format!("{directory}/{path}"), true)],
            Some(path) => vec![(format!("{base}/{path}"), true)],
            None => {
                let ident = &module.ident;
                vec![
                    (format!("{base}/{ident}.rs"), false),
                    (format!("{base}/{ident}/mod.rs"), true),
                ]
            }
        };
        let candidates: Vec<(Option<String>, bool)> = candidates
            .into_iter()
            .map(|(path, mod_rs)| (normalized(&path), mod_rs))
            .collect();
        if candidates.iter().any(|(path, _)| {
            !path
                .as_deref()
                .is_some_and(|path| path.starts_with(&format!("{src}/")))
        }) {
            continue;
        }
        let found = candidates.iter().find_map(|(path, mod_rs)| {
            path.as_ref()
                .filter(|path| listed.contains(*path))
                .map(|path| (path, *mod_rs))
        });
        let Some((path, mod_rs)) = found else {
            let looked: Vec<String> = candidates
                .into_iter()
                .filter_map(|(path, _)| path)
                .collect();
            return Err(format!(
                "{name}: `mod {}` has no file: {} does not exist",
                module.ident,
                looked.join(" or ")
            ));
        };
        children.push(Pending {
            name: path.clone(),
            mod_rs,
        });
    }

    Ok(())
}

/// Returns the value of the `#[path = "…"]` attribute among `attributes`.
fn path_attribute(attributes: &[Attribute]) -> Option<String> {
    attributes
        .iter()
        .find_map(|attribute| match &attribute.meta {
            Meta::NameValue(pair) if pair.path.is_ident("path") => match &pair.value {
                Expr::Lit(ExprLit {
                    lit: Lit::Str(path),
                    ..
                }) => Some(path.value()),
                _ => None,
            },
            _ => None,
        })
}

/// Returns `path` with its `.` and `..` components resolved, or `None` when
/// it climbs above the repository root.
fn normalized(path: &str) -> Option<String> {
    let mut components: Vec<&str> = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                components.pop()?;
            }
            _ => components.push(component),
        }
    }

    Some(components.join("/"))
}

/// Parses the Rust source `text` of the file `name`.
///
/// # Errors
/// Returns an error naming the line and column `syn` stopped at.
pub(crate) fn parse_rust(text: &str, name: &str) -> Result<syn::File, String> {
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
pub(crate) fn test_only(attributes: &[Attribute]) -> bool {
    attributes
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg"))
        .filter_map(|attribute| attribute.parse_args::<Meta>().ok())
        .any(|predicate| without_test(&predicate) == Some(false))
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
#[path = "module_tree_test.rs"]
mod tests;
