//! The instructions the planner sends a model, compared with the evaluation
//! inventory: its guide, the description and arguments of each read-only
//! tool, the guide and the three tools it adds when it reads repositories, and
//! the schema its answer must match.

use std::path::Path;

use ag_evaluation::inventory::{self, Discovered, Inventory};
use serde_json::Value;

use crate::planner::answer::proposal_schema_value;
use crate::planner::evaluation::case_names;
use crate::planner::prompt::{GUIDE, REPOSITORY_GUIDE};
use crate::planner::repository;
use crate::planner::tool::{Kind, definition};
use crate::snapshot::tool::Kind as RepositoryKind;

/// The evaluation inventory of the repository, relative to the crate. A test
/// reads it when it runs, so it is no input the crate's consumers depend on.
const INVENTORY: &str = "../../evaluations/inventory.toml";

/// Directory of the planner, which starts the `source` of each entry its
/// tests compare.
const PLANNER: &str = "crates/ag-sync/src/planner/";

/// Returns the parsed inventory of the repository.
fn read_inventory() -> Inventory {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(INVENTORY);
    let text = std::fs::read_to_string(&path).expect("evaluations/inventory.toml");

    inventory::parse(&text).expect("a valid inventory")
}

/// Returns `value` with every object's keys in sorted order, so the text does
/// not depend on how `serde_json` orders maps in a build.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();

            Value::Object(
                keys.into_iter()
                    .map(|key| (key.clone(), sorted(&object[key])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// Returns the instruction named `name` of the file `file`, whose text is
/// `text`.
fn instruction(file: &str, name: &str, text: &str) -> Discovered {
    Discovered {
        sha256: inventory::digest(text.as_bytes()),
        source: format!("{PLANNER}{file}#{name}"),
    }
}

/// Returns every instruction the planner builds, as the inventory lists
/// them.
fn runtime_instructions() -> Vec<Discovered> {
    let mut found = vec![instruction("prompt.rs", "planning_guide", GUIDE)];
    for kind in Kind::ALL {
        let definition = definition(kind);
        found.push(instruction(
            "tool.rs",
            definition.name,
            &format!(
                "{}\n{}",
                definition.description,
                sorted(&definition.parameters)
            ),
        ));
    }
    found.push(instruction(
        "prompt.rs",
        "repository_guide",
        REPOSITORY_GUIDE,
    ));
    for kind in RepositoryKind::ALL {
        let definition = repository::definition(kind);
        found.push(instruction(
            "repository.rs",
            definition.name,
            &format!(
                "{}\n{}",
                definition.description,
                sorted(&definition.parameters)
            ),
        ));
    }
    found.push(instruction(
        "answer.rs",
        "proposal_schema",
        &sorted(&proposal_schema_value()).to_string(),
    ));

    found
}

/// Returns what is wrong with the entries of `inventory` that name the
/// planner's instructions, compared with `found`.
fn problems(inventory: &Inventory, found: &[Discovered]) -> Vec<String> {
    let names = case_names();
    let mine = Inventory {
        entries: inventory
            .entries
            .iter()
            .filter(|entry| entry.source.starts_with(PLANNER))
            .cloned()
            .collect(),
    };

    inventory::check(&mine, found, &names).problems
}

#[test]
fn every_planner_instruction_is_listed_in_the_inventory_with_its_current_hash() {
    // Arrange
    let inventory = read_inventory();

    // Act
    let problems = problems(&inventory, &runtime_instructions());

    // Assert
    assert!(
        problems.is_empty(),
        "review each instruction, then fix evaluations/inventory.toml:\n{}",
        problems.join("\n")
    );
}

#[test]
fn the_planner_builds_its_guides_its_tools_and_its_schema() {
    // Arrange
    let found = runtime_instructions();

    // Act
    let sources: Vec<&str> = found.iter().map(|item| item.source.as_str()).collect();

    // Assert
    assert_eq!(sources.len(), 11);
    for source in [
        "crates/ag-sync/src/planner/prompt.rs#planning_guide",
        "crates/ag-sync/src/planner/tool.rs#list_milestones",
        "crates/ag-sync/src/planner/tool.rs#get_milestone",
        "crates/ag-sync/src/planner/tool.rs#list_tasks",
        "crates/ag-sync/src/planner/tool.rs#get_task",
        "crates/ag-sync/src/planner/tool.rs#search_tasks",
        "crates/ag-sync/src/planner/prompt.rs#repository_guide",
        "crates/ag-sync/src/planner/repository.rs#list_files",
        "crates/ag-sync/src/planner/repository.rs#read_file",
        "crates/ag-sync/src/planner/repository.rs#search_text",
        "crates/ag-sync/src/planner/answer.rs#proposal_schema",
    ] {
        assert!(sources.contains(&source), "{source}");
    }
}

#[test]
fn a_planner_instruction_missing_from_the_inventory_fails_the_check() {
    // Arrange
    let mut inventory = read_inventory();
    inventory
        .entries
        .retain(|entry| !entry.source.ends_with("tool.rs#get_task"));

    // Act
    let problems = problems(&inventory, &runtime_instructions());

    // Assert
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].starts_with(
            "`crates/ag-sync/src/planner/tool.rs#get_task` is an instruction missing from the \
             inventory"
        ),
        "{}",
        problems[0]
    );
}

#[test]
fn an_edited_planner_instruction_fails_the_check_with_its_new_hash() {
    // Arrange
    let inventory = read_inventory();
    let mut found = runtime_instructions();
    let edited = inventory::digest(b"edited");
    found[0].sha256.clone_from(&edited);

    // Act
    let problems = problems(&inventory, &found);

    // Assert
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].starts_with(
            "`crates/ag-sync/src/planner/prompt.rs#planning_guide` changed since entry "
        ),
        "{}",
        problems[0]
    );
    assert!(problems[0].ends_with(&edited), "{}", problems[0]);
}

#[test]
fn an_entry_for_an_instruction_the_planner_no_longer_builds_fails_the_check() {
    // Arrange
    let inventory = read_inventory();
    let mut found = runtime_instructions();
    found.retain(|item| !item.source.ends_with("tool.rs#get_task"));

    // Act
    let problems = problems(&inventory, &found);

    // Assert
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].contains("which is not an instruction; remove the entry"),
        "{}",
        problems[0]
    );
}
