//! Checks the cases of this binary against `evaluations/inventory.toml`.

use std::collections::{BTreeMap, BTreeSet};

use ag_evaluation::inventory::{self, Entry};

use crate::{case, contributor_guide, skill};

/// Crates whose instruction files the cases of this binary grade.
const CRATES: [&str; 2] = ["crates/ag-harness/", "crates/ag-router/"];

/// Guides and skills of the terminal app, whose cases are in
/// `apps/agentty/tests/support/`, in path order. Every other one has its cases
/// here.
const APP_SOURCES: [&str; 23] = [
    "apps/agentty/AGENTS.md",
    "apps/agentty/src/AGENTS.md",
    "apps/agentty/src/app/AGENTS.md",
    "apps/agentty/src/domain/AGENTS.md",
    "apps/agentty/src/infra/AGENTS.md",
    "apps/agentty/src/runtime/AGENTS.md",
    "apps/agentty/src/ui/AGENTS.md",
    "apps/agentty/tests/e2e/AGENTS.md",
    "crates/ag-agent/AGENTS.md",
    "crates/ag-clipboard/AGENTS.md",
    "crates/ag-contracts/AGENTS.md",
    "crates/ag-forge/AGENTS.md",
    "crates/ag-git/AGENTS.md",
    "crates/ag-protocol/AGENTS.md",
    "crates/ag-runtime/AGENTS.md",
    "crates/ag-session/AGENTS.md",
    "crates/ag-store/AGENTS.md",
    "crates/ag-tui-text/AGENTS.md",
    "crates/ag-worker/AGENTS.md",
    "skills/maintain-e2e-image/SKILL.md",
    "skills/refresh-feature-recordings/SKILL.md",
    "skills/verify-forge-text/SKILL.md",
    "skills/write-feature-tests/SKILL.md",
];

/// Returns every listed instruction.
fn entries() -> Vec<Entry> {
    let text = case::repository_text("evaluations/inventory.toml").expect("the inventory");

    inventory::parse(&text).expect("a valid inventory").entries
}

/// Returns whether the instruction at `source` is a contributor guide or a
/// skill, which an agent reads and no text of a model request carries.
fn is_guide_or_skill(source: &str) -> bool {
    source.ends_with("AGENTS.md") || source.ends_with("/SKILL.md")
}

/// Returns the listed instructions the Harness and the router send.
fn sent_instructions() -> Vec<Entry> {
    entries()
        .into_iter()
        .filter(|instruction| {
            CRATES
                .iter()
                .any(|path| instruction.source.starts_with(path))
        })
        .filter(|instruction| !is_guide_or_skill(&instruction.source))
        .collect()
}

/// Returns the names of the guide and skill cases, by the instruction each
/// grades, in the order of their rows.
fn guide_and_skill_cases() -> BTreeMap<String, Vec<&'static str>> {
    let mut cases: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (source, name) in contributor_guide::sources()
        .into_iter()
        .chain(skill::sources())
    {
        cases.entry(source).or_default().push(name);
    }

    cases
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
fn every_guide_and_skill_outside_the_app_has_a_case_here() {
    // Arrange
    let covered = guide_and_skill_cases();

    // Act
    let uncovered: BTreeSet<String> = entries()
        .into_iter()
        .map(|instruction| instruction.source)
        .filter(|source| is_guide_or_skill(source) && !covered.contains_key(source))
        .collect();

    // Assert
    assert!(
        uncovered.iter().eq(APP_SOURCES),
        "give each of these a case, unless the app grades it, and keep `APP_SOURCES` current: \
         {uncovered:#?}"
    );
}

#[test]
fn a_guide_or_skill_lists_its_cases_here_in_their_order() {
    // Arrange
    let entries = entries();
    let cases = guide_and_skill_cases();
    let graded: BTreeSet<&str> = cases.values().flatten().copied().collect();

    for (source, names) in &cases {
        let entry = entries
            .iter()
            .find(|entry| entry.source == *source)
            .expect("an inventory entry");

        // Act
        let listed: Vec<&str> = entry
            .cases
            .iter()
            .map(String::as_str)
            .filter(|name| graded.contains(name))
            .collect();

        // Assert
        assert_eq!(listed, *names, "{source}: list its cases in the inventory");
        assert_eq!(entry.unreachable, None, "{source}");
    }
}

#[test]
fn every_case_has_one_name_and_is_listed_by_an_instruction_it_grades() {
    // Arrange
    let instructions = sent_instructions();
    let graded_by_row = guide_and_skill_cases();
    let listed: BTreeSet<&str> = instructions
        .iter()
        .flat_map(|instruction| &instruction.cases)
        .map(String::as_str)
        .chain(graded_by_row.values().flatten().copied())
        .collect();
    let cases = case::cases();

    // Act
    let names: BTreeSet<&str> = cases.iter().map(|case| case.name).collect();
    let unlisted: Vec<&&str> = names.difference(&listed).collect();

    // Assert
    assert_eq!(names.len(), cases.len());
    assert_eq!(unlisted, Vec::<&&str>::new());
}
