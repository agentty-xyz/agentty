//! Checks the cases of this binary against `evaluations/inventory.toml`.

use std::collections::BTreeSet;
use std::path::Path;

use ag_evaluation::inventory::{self, Entry};

use crate::case;

/// Crates whose instruction files the cases of this binary grade.
const CRATES: [&str; 2] = ["crates/ag-harness/", "crates/ag-router/"];

/// Returns the listed instructions the Harness and the router send, their
/// `AGENTS.md` guides aside: agents read those, no model request carries them.
fn sent_instructions() -> Vec<Entry> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evaluations/inventory.toml");
    let text = std::fs::read_to_string(path).expect("the inventory");

    inventory::parse(&text)
        .expect("a valid inventory")
        .entries
        .into_iter()
        .filter(|instruction| {
            CRATES
                .iter()
                .any(|path| instruction.source.starts_with(path))
        })
        .filter(|instruction| !instruction.source.ends_with("AGENTS.md"))
        .collect()
}

#[test]
fn every_text_the_harness_or_the_router_sends_has_a_case_here() {
    // Arrange
    let known: BTreeSet<&str> = case::cases().iter().map(|case| case.name).collect();

    // Act
    let uncovered: Vec<String> = sent_instructions()
        .into_iter()
        .filter(|instruction| {
            !instruction
                .cases
                .iter()
                .any(|name| known.contains(name.as_str()))
        })
        .map(|instruction| instruction.source)
        .collect();

    // Assert
    assert_eq!(uncovered, Vec::<String>::new());
}

#[test]
fn every_case_has_one_name_and_is_listed_by_an_instruction_it_grades() {
    // Arrange
    let instructions = sent_instructions();
    let listed: BTreeSet<&str> = instructions
        .iter()
        .flat_map(|instruction| &instruction.cases)
        .map(String::as_str)
        .collect();
    let cases = case::cases();

    // Act
    let names: BTreeSet<&str> = cases.iter().map(|case| case.name).collect();
    let unlisted: Vec<&&str> = names.difference(&listed).collect();

    // Assert
    assert_eq!(names.len(), cases.len());
    assert_eq!(unlisted, Vec::<&&str>::new());
}
