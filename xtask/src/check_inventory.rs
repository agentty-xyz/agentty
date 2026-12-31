//! Check that `evaluations/inventory.toml` lists every instruction of this
//! repository with its current hash and a graded case, and that no Rust source
//! writes a note to a model inline.
//!
//! An instruction is a text a model reads: a file in a crate's `template`
//! directory, a bundled agent definition, a contributor guide, a skill, or the
//! recorded definitions of the Harness built-in tools and of its `delegate`
//! tool. Those tool descriptions are Rust constants, so the golden files that
//! Harness tests compare with the definitions they send stand in for them.
//!
//! This check reads the sources and runs none of them. It takes a case for
//! real when a test source under `apps/` or `crates/` holds its name as a
//! string literal outside a comment, and leaves the hash of an instruction that
//! Rust code builds, an entry such as `crates/x/src/y.rs#name`, to the test of
//! the crate that owns it.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path};

use ag_evaluation::inventory::{self, Discovered, Inventory};
use tracing::info;

use crate::repository;

/// The inventory, relative to the repository root.
const INVENTORY: &str = "evaluations/inventory.toml";

/// Golden files of the definitions the Harness advertises for its built-in
/// tools and for its experimental `delegate` tool.
const TOOL_DEFINITIONS: [&str; 2] = [
    "crates/ag-harness/src/harness_test/builtin_definitions.json",
    "crates/ag-harness/src/harness_test/delegate_definition.json",
];

/// Text that marks a note the Harness or the router writes to a model. Such a
/// note belongs in a template file, so no line of Rust code may hold one.
const NOTE_MARKERS: [&str; 2] = ["[harness]", "[application instructions"];

/// Checks the inventory of the current directory's checkout.
///
/// # Errors
/// Returns an error for unreadable inputs or everything the inventory lacks.
pub(crate) fn run() -> Result<(), String> {
    let count = check(Path::new("git"), Path::new("."))?;
    info!("Instruction inventory passed ({count} instructions).");

    Ok(())
}

/// Checks the inventory of the checkout at `root`, whose files the Git
/// executable `git` lists, and returns how many instructions it lists.
fn check(git: &Path, root: &Path) -> Result<usize, String> {
    let inventory = inventory::parse(&read(root, INVENTORY)?)
        .map_err(|error| format!("{INVENTORY}: {error}"))?;
    let sources = Sources::read(git, root, &inventory)?;
    let names: Vec<&str> = sources.cases.iter().map(String::as_str).collect();
    let mut problems = inventory::check(&inventory, &sources.instructions, &names).problems;
    problems.extend(
        sources.inline_notes.iter().map(|path| {
            format!("{path}: move the note it writes to a model into a `template` file")
        }),
    );
    if problems.is_empty() {
        return Ok(inventory.entries.len());
    }

    Err(format!("{INVENTORY}:\n{}", problems.join("\n")))
}

/// What the files of a checkout hold that the check compares.
#[derive(Default)]
struct Sources {
    /// The listed case names that a test source holds as a string literal.
    cases: BTreeSet<String>,
    /// Production Rust sources that write a note to a model.
    inline_notes: Vec<String>,
    /// Every instruction, with those Rust code builds as the inventory lists
    /// them.
    instructions: Vec<Discovered>,
}

impl Sources {
    /// Reads the files of the checkout at `root`. A file Git still lists but
    /// the checkout no longer has, a hidden one, and a link are skipped.
    fn read(git: &Path, root: &Path, inventory: &Inventory) -> Result<Self, String> {
        let listed: BTreeSet<&str> = inventory
            .entries
            .iter()
            .flat_map(|entry| &entry.cases)
            .map(String::as_str)
            .collect();
        let mut sources = Self::default();
        for path in repository::git_files(git, root)? {
            let Some(parts) = visible_parts(&path) else {
                continue;
            };
            let is_file = fs::symlink_metadata(root.join(&path))
                .is_ok_and(|metadata| metadata.file_type().is_file());
            if !is_file {
                continue;
            }
            let source = parts.join("/");
            if is_instruction(&parts) {
                sources.instructions.push(Discovered {
                    sha256: inventory::digest(read(root, &source)?.as_bytes()),
                    source,
                });
            } else if is_test_source(&parts) {
                let text = read(root, &source)?;
                sources.cases.extend(
                    code_lines(&text)
                        .flat_map(|line| line.split('"'))
                        .filter(|text| listed.contains(text))
                        .map(str::to_owned),
                );
            } else if is_production_source(&parts) {
                sources
                    .instructions
                    .extend(built_instructions(inventory, &source));
                if writes_note(&read(root, &source)?) {
                    sources.inline_notes.push(source);
                }
            }
        }

        Ok(sources)
    }
}

/// Returns the instructions `inventory` lists as built by the Rust source
/// `source`, with the hashes it gives them.
fn built_instructions(inventory: &Inventory, source: &str) -> impl Iterator<Item = Discovered> {
    inventory
        .entries
        .iter()
        .filter(move |entry| entry.source.split('#').next() == Some(source))
        .map(|entry| Discovered {
            sha256: entry.sha256.clone(),
            source: entry.source.clone(),
        })
}

/// Reads the file `relative` of the checkout at `root`.
fn read(root: &Path, relative: &str) -> Result<String, String> {
    fs::read_to_string(root.join(relative))
        .map_err(|error| format!("Failed to read {relative}: {error}"))
}

/// Returns the names `path` is made of, or `None` when one is hidden or is no
/// plain UTF-8 name.
fn visible_parts(path: &Path) -> Option<Vec<&str>> {
    path.components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str().filter(|name| !name.starts_with('.')),
            _ => None,
        })
        .collect()
}

/// Returns whether the file of path `parts` holds an instruction.
fn is_instruction(parts: &[&str]) -> bool {
    match parts {
        [.., "AGENTS.md"]
        | ["skills", _, "SKILL.md"]
        | ["crates", "ag-session", "src", "agents", _, "agent.md"] => true,
        ["crates" | "apps", _, "src", parents @ .., _] if parents.contains(&"template") => true,
        _ => TOOL_DEFINITIONS.contains(&parts.join("/").as_str()),
    }
}

/// Returns whether the file of path `parts` is a Rust source of a crate's
/// tests.
fn is_test_source(parts: &[&str]) -> bool {
    is_crate_source(parts)
        && parts
            .iter()
            .any(|part| part.ends_with("_test") || part.ends_with("_test.rs") || *part == "tests")
}

/// Returns whether the file of path `parts` is a Rust source that a crate
/// ships.
fn is_production_source(parts: &[&str]) -> bool {
    is_crate_source(parts) && !is_test_source(parts) && parts[2] == "src"
}

/// Returns whether the file of path `parts` is a Rust source of a crate under
/// `apps/` or `crates/`.
fn is_crate_source(parts: &[&str]) -> bool {
    matches!(parts, ["crates" | "apps", _, _, ..])
        && parts
            .last()
            .is_some_and(|name| Path::new(name).extension().is_some_and(|kind| kind == "rs"))
}

/// Returns the lines of the Rust source `text` that are no comment.
fn code_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
}

/// Returns whether a line of the Rust source `text` that is no comment holds
/// a note to a model.
fn writes_note(text: &str) -> bool {
    code_lines(text).any(|line| NOTE_MARKERS.iter().any(|marker| line.contains(marker)))
}

#[cfg(test)]
#[path = "check_inventory_test.rs"]
mod tests;
