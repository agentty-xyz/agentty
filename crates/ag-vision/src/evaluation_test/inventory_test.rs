//! The instructions a review sends a model, compared with the evaluation
//! inventory: the prompt's template, the sentence that says what of the
//! repository a review can read, the descriptions and schemas of the three
//! tools, and the output schema.
//!
//! The templates live in `templates/`, outside the `template` directories the
//! repository-wide inventory test discovers, so each entry names the Rust
//! source that renders its template, this test compares its text, and a file
//! in `templates/` that [`TEMPLATES`] does not name fails.

use std::path::Path;

use ag_evaluation::inventory::{self, Discovered, Inventory};
use serde_json::Value;
use tempfile::TempDir;

use crate::agent::review_schema_value;
use crate::evaluation::case::case_names;
use crate::prompt::scope_sentence;
use crate::report::ContextScope;
use crate::tool::ReviewTree;

/// The evaluation inventory of the repository, relative to the crate. A test
/// reads it when it runs, so it is no input the crate's consumers depend on.
const INVENTORY: &str = "../../evaluations/inventory.toml";

/// The crate's template directory, relative to the crate.
const TEMPLATE_DIR: &str = "templates";

/// Each file of [`TEMPLATE_DIR`], with the function of `src/prompt.rs` that
/// renders it and names its inventory entry.
const TEMPLATES: [(&str, &str); 1] = [("review.txt", "review_prompt")];

/// Directory of the crate, which starts the `source` of each entry its tests
/// compare.
const CRATE: &str = "crates/ag-vision/";

/// The `owner` of the crate's entries.
const OWNER: &str = "ag-vision";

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

/// Returns the instruction named `name` of the crate's file `file`, whose
/// text is `text`.
fn instruction(file: &str, name: &str, text: &str) -> Discovered {
    Discovered {
        sha256: inventory::digest(text.as_bytes()),
        source: format!("{CRATE}{file}#{name}"),
    }
}

/// Returns every instruction a review sends, as the inventory lists them.
fn runtime_instructions() -> Vec<Discovered> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(TEMPLATE_DIR);
    let mut found: Vec<Discovered> = TEMPLATES
        .into_iter()
        .map(|(file, name)| {
            let template =
                std::fs::read_to_string(directory.join(file)).expect("the prompt's template");

            instruction("src/prompt.rs", name, &template)
        })
        .collect();
    for (scope, name) in ContextScope::ALL.into_iter().zip([
        "scope_repository",
        "scope_changed_files",
        "scope_diff_only",
    ]) {
        found.push(instruction("src/prompt.rs", name, scope_sentence(scope)));
    }
    let directory = TempDir::new().expect("a temporary directory");
    let tools = ReviewTree::new(directory.path())
        .and_then(|tree| tree.tools())
        .expect("the tree's tools");
    for tool in tools {
        let definition = tool.definition();
        found.push(instruction(
            "src/tool.rs",
            definition.name(),
            &format!(
                "{}\n{}",
                definition.description(),
                sorted(definition.parameters())
            ),
        ));
    }
    found.push(instruction(
        "src/agent.rs",
        "review_schema",
        &sorted(&review_schema_value()).to_string(),
    ));

    found
}

/// Returns what is wrong with the entries of `inventory` that name the
/// crate's instructions, compared with `found`.
fn problems(inventory: &Inventory, found: &[Discovered]) -> Vec<String> {
    let mine = Inventory {
        entries: inventory
            .entries
            .iter()
            .filter(|entry| entry.source.starts_with(CRATE) && entry.source.contains('#'))
            .cloned()
            .collect(),
    };

    inventory::check(&mine, found, &case_names()).problems
}

#[test]
fn every_instruction_is_listed_in_the_inventory_with_its_current_hash() {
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
fn the_inventory_covers_the_prompt_each_scope_sentence_tool_and_the_output_schema() {
    // Arrange
    let found = runtime_instructions();

    // Act
    let sources: Vec<&str> = found.iter().map(|item| item.source.as_str()).collect();

    // Assert
    assert_eq!(
        sources,
        [
            "crates/ag-vision/src/prompt.rs#review_prompt",
            "crates/ag-vision/src/prompt.rs#scope_repository",
            "crates/ag-vision/src/prompt.rs#scope_changed_files",
            "crates/ag-vision/src/prompt.rs#scope_diff_only",
            "crates/ag-vision/src/tool.rs#list_directory",
            "crates/ag-vision/src/tool.rs#read_file",
            "crates/ag-vision/src/tool.rs#search_text",
            "crates/ag-vision/src/agent.rs#review_schema",
        ]
    );
}

#[test]
fn every_file_in_the_template_directory_is_an_instruction_the_inventory_compares() {
    // Arrange
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(TEMPLATE_DIR);

    // Act
    let mut files: Vec<String> = std::fs::read_dir(&directory)
        .expect("the template directory")
        .map(|entry| {
            entry
                .expect("a template directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    files.sort();

    // Assert
    assert_eq!(
        files,
        TEMPLATES.map(|(file, _)| file.to_owned()),
        "name each template in `TEMPLATES` and list it in evaluations/inventory.toml"
    );
}

#[test]
fn an_instruction_missing_from_the_inventory_fails_the_check() {
    // Arrange
    let mut inventory = read_inventory();
    inventory
        .entries
        .retain(|entry| entry.source != "crates/ag-vision/src/tool.rs#read_file");

    // Act
    let problems = problems(&inventory, &runtime_instructions());

    // Assert
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].starts_with(
            "`crates/ag-vision/src/tool.rs#read_file` is an instruction missing from the inventory"
        ),
        "{}",
        problems[0]
    );
}

#[test]
fn an_edited_instruction_fails_the_check_with_its_new_hash() {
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
        problems[0].starts_with("`crates/ag-vision/src/prompt.rs#review_prompt` changed since"),
        "{}",
        problems[0]
    );
    assert!(problems[0].ends_with(&edited), "{}", problems[0]);
}

#[test]
fn every_case_is_listed_by_an_instruction_it_grades() {
    // Arrange
    let inventory = read_inventory();

    // Act
    let unlisted: Vec<&str> = case_names()
        .into_iter()
        .filter(|name| {
            !inventory
                .entries
                .iter()
                .filter(|entry| entry.owner == OWNER)
                .any(|entry| entry.cases.iter().any(|case| case == name))
        })
        .collect();

    // Assert
    assert_eq!(unlisted, Vec::<&str>::new());
}

#[test]
fn a_case_the_crate_does_not_define_fails_the_check() {
    // Arrange
    let mut inventory = read_inventory();
    let entry = inventory
        .entries
        .iter_mut()
        .find(|entry| entry.source == "crates/ag-vision/src/tool.rs#read_file")
        .expect("the read_file entry");
    entry.cases.push("vision-no-such-case".to_owned());

    // Act
    let problems = problems(&inventory, &runtime_instructions());

    // Assert
    assert_eq!(
        problems,
        ["entry `vision-tool-read_file` lists unknown case `vision-no-such-case`"]
    );
}
