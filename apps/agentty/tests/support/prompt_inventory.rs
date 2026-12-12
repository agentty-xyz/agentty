//! Finds the instructions of the repository for the inventory check.
//!
//! An instruction is a text a model reads: a file in a crate's `template`
//! directory, a bundled agent definition, a contributor guide, a skill, or the
//! recorded definitions of the Harness built-in tools and of its `delegate`
//! tool. Those tool descriptions are Rust constants, so the golden files that
//! Harness tests compare with the definitions they send stand in for them.

use std::io;
use std::path::{Component, Path};

use ag_evaluation::inventory::{Discovered, digest};
use ignore::WalkBuilder;

/// Golden file of the definitions the Harness advertises for its built-ins.
const BUILTIN_DEFINITIONS: &str = "crates/ag-harness/src/harness_test/builtin_definitions.json";

/// Golden file of the definition the Harness advertises for its experimental
/// `delegate` tool.
const DELEGATE_DEFINITION: &str = "crates/ag-harness/src/harness_test/delegate_definition.json";

/// Text that marks a note the Harness or the router writes to a model. Such a
/// note belongs in a template file, so no line of Rust code may hold one.
const NOTE_MARKERS: [&str; 2] = ["[harness]", "[application instructions"];

/// Returns whether the file at `path`, relative to the repository root,
/// holds an instruction.
pub(crate) fn is_instruction(path: &Path) -> bool {
    let parts: Vec<&str> = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    let Some((name, parents)) = parts.split_last() else {
        return false;
    };

    *name == "AGENTS.md"
        || path == Path::new(BUILTIN_DEFINITIONS)
        || path == Path::new(DELEGATE_DEFINITION)
        || matches!(parts.as_slice(), ["skills", _, "SKILL.md"])
        || matches!(
            parts.as_slice(),
            ["crates", "ag-session", "src", "agents", _, "agent.md"]
        )
        || matches!(
            parts.as_slice(),
            ["crates" | "apps", _, "src", ..]
                if parents.contains(&"template")
        )
}

/// Returns every instruction under `root` with the SHA-256 of its text,
/// sorted by path.
///
/// # Errors
///
/// Returns an error when a directory or file cannot be read.
pub(crate) fn discover(root: &Path) -> io::Result<Vec<Discovered>> {
    let mut found = Vec::new();
    for path in files(root)? {
        let relative = path.strip_prefix(root).unwrap_or(&path);
        if is_instruction(relative) {
            found.push(Discovered {
                sha256: digest(&std::fs::read(&path)?),
                source: slash_path(relative),
            });
        }
    }
    found.sort_by(|left, right| left.source.cmp(&right.source));

    Ok(found)
}

/// Returns the paths of the Rust sources under `crates/*/src` and `apps/*/src`
/// that write a note to a model inline, such as a `[harness]` note, instead of
/// loading it from a template file. Test sources are skipped.
///
/// # Errors
///
/// Returns an error when a directory or file cannot be read.
pub(crate) fn inline_notes(root: &Path) -> io::Result<Vec<String>> {
    let mut inline = Vec::new();
    for path in files(root)? {
        let relative = path.strip_prefix(root).unwrap_or(&path);
        if !is_production_source(relative) {
            continue;
        }
        let text = std::fs::read_to_string(&path)?;
        let writes_note = text
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .any(|line| NOTE_MARKERS.iter().any(|marker| line.contains(marker)));
        if writes_note {
            inline.push(slash_path(relative));
        }
    }
    inline.sort();

    Ok(inline)
}

/// Returns whether `path`, relative to the repository root, is a Rust source
/// of a crate that is not a test.
fn is_production_source(path: &Path) -> bool {
    let parts: Vec<&str> = path
        .components()
        .filter_map(|part| part.as_os_str().to_str())
        .collect();
    let in_source = matches!(parts.as_slice(), ["crates" | "apps", _, "src", ..]);
    let in_test = parts
        .iter()
        .any(|part| part.ends_with("_test") || part.ends_with("_test.rs") || *part == "tests");

    in_source && !in_test && path.extension().is_some_and(|extension| extension == "rs")
}

/// Lists the files under `root` that its own ignore files do not exclude,
/// without hidden ones, and without following links. Ignore files of parent
/// directories and the user's global excludes do not apply, so the result is
/// the same on every machine.
fn files(root: &Path) -> io::Result<Vec<std::path::PathBuf>> {
    let mut paths = Vec::new();
    let walk = WalkBuilder::new(root)
        .require_git(false)
        .parents(false)
        .git_global(false)
        .git_exclude(false)
        .build();
    for entry in walk {
        let entry = entry.map_err(io::Error::other)?;
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            paths.push(entry.into_path());
        }
    }

    Ok(paths)
}

/// Renders `path` with `/` separators, as the inventory spells it.
fn slash_path(path: &Path) -> String {
    path.components()
        .filter_map(|part| part.as_os_str().to_str())
        .collect::<Vec<_>>()
        .join("/")
}
