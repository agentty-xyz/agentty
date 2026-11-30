//! The module tree of a crate, and the `cfg` conditions only tests compile.

use std::collections::{BTreeMap, BTreeSet};

use super::{module_files, test_only};

/// Returns the files `module_files` reaches in `crates/a/src`, which holds
/// `files`, by name below it.
fn reached(files: &[(&str, &str)]) -> Result<Vec<String>, String> {
    let files: BTreeMap<String, String> = files
        .iter()
        .map(|(name, text)| (format!("crates/a/src/{name}"), (*text).to_string()))
        .collect();
    let listed: BTreeSet<String> = files.keys().cloned().collect();
    let mut read = |name: &str| {
        files
            .get(name)
            .cloned()
            .ok_or_else(|| format!("cannot read {name}"))
    };

    module_files("crates/a/src", &listed, &mut read).map(|files| {
        files
            .into_iter()
            .map(|file| file.name.trim_start_matches("crates/a/src/").to_string())
            .collect()
    })
}

#[test]
fn the_tree_follows_mod_declarations_as_the_compiler_does() {
    // Arrange
    let files = [
        (
            "lib.rs",
            "mod a;\nmod b;\n#[cfg(test)]\nmod t;\n#[cfg(all(test, unix))]\n#[path = \
             \"x_test.rs\"]\nmod x;\nmod inline {\n    mod deep;\n    #[path = \"q.rs\"]\n    mod \
             q;\n}\n#[path = \"../../outside/far.rs\"]\nmod far;\n#[path = \"renamed.rs\"]\nmod \
             p;\nmod a;\n#[path = \"../../../../../above.rs\"]\nmod above;\n#[path = 1]\nmod \
             odd;\n#[path = \"./dot.rs\"]\nmod dot;",
        ),
        (
            "a.rs",
            "mod child;\nmod in_a {\n    #[path = \"r.rs\"]\n    mod r;\n}",
        ),
        ("a/child.rs", ""),
        ("a/in_a/r.rs", ""),
        ("b/mod.rs", "mod leaf;"),
        ("b/leaf.rs", ""),
        ("t.rs", ""),
        ("x_test.rs", ""),
        ("inline/deep.rs", ""),
        ("inline/q.rs", ""),
        ("renamed.rs", "mod sub;"),
        ("sub.rs", ""),
        ("undeclared.rs", ""),
        ("odd.rs", ""),
        ("dot.rs", ""),
        ("bin/tool.rs", ""),
        ("bin/multi/main.rs", "mod helper;"),
        ("bin/multi/helper.rs", ""),
        ("bin/multi/other/deeper.rs", ""),
    ];

    // Act
    let names = reached(&files);

    // Assert
    assert_eq!(
        names,
        Ok([
            "bin/multi/main.rs",
            "bin/multi/helper.rs",
            "bin/tool.rs",
            "lib.rs",
            "a.rs",
            "a/child.rs",
            "a/in_a/r.rs",
            "b/mod.rs",
            "b/leaf.rs",
            "inline/deep.rs",
            "inline/q.rs",
            "renamed.rs",
            "sub.rs",
            "odd.rs",
            "dot.rs",
        ]
        .map(String::from)
        .to_vec())
    );
}

#[test]
fn a_module_without_its_file_or_a_file_that_cannot_be_read_fails() {
    // Arrange
    let cases: [&[(&str, &str)]; 4] = [
        &[("main.rs", "mod gone;")],
        &[("main.rs", "#[path = \"gone.rs\"]\nmod gone;")],
        &[("main.rs", "mod a;\nfn {")],
        &[("main.rs", "mod a;"), ("a/mod.rs", "mod b;")],
    ];

    // Act
    let errors: Vec<String> = cases
        .iter()
        .map(|files| reached(files).expect_err("the tree fails"))
        .collect();

    // Assert
    assert_eq!(
        errors[0],
        "crates/a/src/main.rs: `mod gone` has no file: crates/a/src/gone.rs or \
         crates/a/src/gone/mod.rs does not exist"
    );
    assert_eq!(
        errors[1],
        "crates/a/src/main.rs: `mod gone` has no file: crates/a/src/gone.rs does not exist"
    );
    assert!(
        errors[2].starts_with("crates/a/src/main.rs:2:4: `syn` cannot parse this file:"),
        "{errors:?}"
    );
    assert_eq!(
        errors[3],
        "crates/a/src/a/mod.rs: `mod b` has no file: crates/a/src/a/b.rs or \
         crates/a/src/a/b/mod.rs does not exist"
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

#[test]
fn a_file_carries_the_cfg_conditions_of_the_declarations_that_reach_it() {
    // Arrange
    let files: BTreeMap<String, String> = [
        (
            "lib.rs",
            "#[cfg(feature = \"x\")]\nmod a;\n#[cfg(unix)]\nmod inline {\n    mod deep;\n}",
        ),
        ("a.rs", "#[cfg(not(test))]\nmod b;"),
        ("a/b.rs", ""),
        ("inline/deep.rs", ""),
    ]
    .iter()
    .map(|(name, text)| (format!("crates/a/src/{name}"), (*text).to_string()))
    .collect();
    let listed: BTreeSet<String> = files.keys().cloned().collect();

    // Act
    let reached = module_files("crates/a/src", &listed, &mut |name| Ok(files[name].clone()));

    // Assert
    let conditions: Vec<(String, Vec<String>)> = reached
        .expect("the tree is read")
        .into_iter()
        .map(|file| {
            (
                file.name.trim_start_matches("crates/a/src/").to_string(),
                file.conditions.iter().map(ToString::to_string).collect(),
            )
        })
        .collect();
    assert_eq!(
        conditions,
        [
            ("lib.rs".to_string(), Vec::new()),
            ("a.rs".to_string(), vec!["feature = \"x\"".to_string()]),
            (
                "a/b.rs".to_string(),
                vec!["feature = \"x\"".to_string(), "not (test)".to_string()]
            ),
            ("inline/deep.rs".to_string(), vec!["unix".to_string()]),
        ]
    );
}
