//! The instructions Sync's MCP server builds at run time, compared with the
//! evaluation inventory: its instructions, the lines naming the reachable
//! projects, every tool with its schema, the prompts, and the brief of the
//! closing check and of the follow-up of a changed decision. The inventory
//! lists the file that writes the answers and refusals as a whole, so the
//! repository's inventory test compares that one.

use std::path::Path;

use ag_evaluation::inventory::{self, Discovered, Inventory};
use ag_sync_types::decision_record::{DecisionBasis, DecisionRecord};
use rmcp::model::JsonObject;
use serde::Serialize;
use serde_json::{Value, json};

use crate::domain::closing_check;
use crate::domain::decision_change::{self, DecisionChange};
use crate::domain::project::ProjectKey;
use crate::mcp::evaluation::case::case_names;
use crate::mcp::prompt::{
    self, IMPORT_ISSUES, PLAN_GOAL, RUN_WORKER, SETUP_REPOSITORY, WORK_TASKS,
};
use crate::mcp::server::INSTRUCTIONS;
use crate::mcp::{render, tool};
use crate::service::DEFAULT_PLANNER_MODEL;

/// The evaluation inventory of the repository, relative to the crate. A test
/// reads it when it runs, so it is no input the crate's consumers depend on.
const INVENTORY: &str = "../../evaluations/inventory.toml";

/// Directory of the MCP server, which starts the `source` of each entry its
/// tests compare.
const CRATE: &str = "crates/ag-sync/src/mcp/";

/// The `source` of the entry for the brief of a closing check, which the tests
/// here compare too.
const CLOSING_CHECK: &str = "crates/ag-sync/src/domain/closing_check.rs#brief";

/// The `source` of the entry for the brief of the follow-up of a changed
/// decision, which the tests here compare too.
const CHANGED_DECISION: &str = "crates/ag-sync/src/domain/decision_change.rs#brief";

/// The goal the rendered planning prompt carries.
const GOAL: &str = "Ship the goal.";

/// The repository the rendered import prompt carries.
const REPOSITORY: &str = "acme/app";

/// The machine the rendered worker prompt runs.
const WORKER: &str = "studio";

/// The pool the rendered worker prompt names.
const POOL: &str = "home";

/// The key of the project the rendered prompts are for.
const PROJECT: &str = "acme";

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

/// Returns the compact JSON of `value`, with sorted keys.
fn canonical(value: &impl Serialize) -> String {
    sorted(&serde_json::to_value(value).expect("the definition serializes")).to_string()
}

/// Returns the instruction named `name` of the file `file`, whose text is
/// `text`.
fn instruction(file: &str, name: &str, text: &str) -> Discovered {
    Discovered {
        sha256: inventory::digest(text.as_bytes()),
        source: format!("{file}#{name}"),
    }
}

/// Returns the briefs of the follow-ups of a decision that a person changed
/// once and then again.
fn change_briefs() -> String {
    let decision = |basis, choice: &str, undo: Option<&str>| DecisionRecord {
        at_ms: 1,
        basis,
        by_github_id: None,
        by_login: "octocat".to_owned(),
        choice: choice.to_owned(),
        ended_seq: None,
        options: Vec::new(),
        question: "Which store?".to_owned(),
        reason: None,
        seq: 1,
        session: Some("web".to_owned()),
        source_seq: None,
        task: Some(1),
        topic: None,
        undo: undo.map(str::to_owned),
    };
    let agents = decision(DecisionBasis::Agent, "SQLite", Some("Change the flag"));
    let first = decision(DecisionBasis::Person, "Postgres", None);
    let second = decision(DecisionBasis::Person, "Files", None);

    [
        (first.clone(), Vec::new(), [].as_slice()),
        (second, vec![first], [2].as_slice()),
    ]
    .map(|(answer, earlier, outdated)| {
        let change = DecisionChange {
            answer,
            decided: agents.clone(),
            earlier,
        };

        decision_change::brief(1, &change, outdated)
    })
    .join("\n")
}

/// Returns every instruction the server builds, as the inventory lists them.
fn runtime_instructions() -> Vec<Discovered> {
    let key = ProjectKey::parse(PROJECT).expect("a valid key");
    let others = [PROJECT.to_owned(), "other".to_owned()];
    let reach = [
        render::reach(Some(&key), None, false),
        render::reach(Some(&key), Some(&[]), false),
        render::reach(Some(&key), Some(&others), false),
        render::reach(None, None, false),
        render::reach(None, Some(&[]), false),
        render::reach(None, Some(&[]), true),
        render::reach(None, Some(&others), false),
    ]
    .join("\n");
    let arguments: JsonObject = json!({ "goal": GOAL })
        .as_object()
        .cloned()
        .expect("an object");
    let repository: JsonObject = json!({ "repository": REPOSITORY })
        .as_object()
        .cloned()
        .expect("an object");
    let worker: JsonObject = json!({ "worker": WORKER, "pool": POOL, "max_slots": "3" })
        .as_object()
        .cloned()
        .expect("an object");
    let work: JsonObject = json!({ "milestone": "M3", "max_parallel": "3" })
        .as_object()
        .cloned()
        .expect("an object");
    let prompts = |name: &str, arguments: Option<&JsonObject>| {
        let listed: Vec<_> = prompt::prompts()
            .into_iter()
            .filter(|listed| listed.name == name)
            .collect();
        // Only the setup prompt reads the project and whether clients sign in
        // by themselves, so it is rendered for an address that names a project
        // and for one that names none, with and without sign-in.
        let variants: &[(Option<&str>, bool)] = if name == SETUP_REPOSITORY {
            &[
                (Some(PROJECT), true),
                (None, true),
                (Some(PROJECT), false),
                (None, false),
            ]
        } else {
            &[(Some(PROJECT), true)]
        };
        let rendered: Vec<String> = variants
            .iter()
            .map(|(project, signs_in)| {
                canonical(&prompt::get(name, arguments, *project, *signs_in).expect("a prompt"))
            })
            .collect();

        format!("{}\n{}", canonical(&listed), rendered.join("\n"))
    };
    let mut found = vec![
        instruction(
            "crates/ag-sync/src/mcp/server.rs",
            "instructions",
            INSTRUCTIONS,
        ),
        instruction("crates/ag-sync/src/mcp/render.rs", "reach", &reach),
        instruction(
            "crates/ag-sync/src/mcp/prompt.rs",
            PLAN_GOAL,
            &prompts(PLAN_GOAL, Some(&arguments)),
        ),
        instruction(
            "crates/ag-sync/src/mcp/prompt.rs",
            SETUP_REPOSITORY,
            &prompts(SETUP_REPOSITORY, None),
        ),
        instruction(
            "crates/ag-sync/src/mcp/prompt.rs",
            IMPORT_ISSUES,
            &prompts(IMPORT_ISSUES, Some(&repository)),
        ),
        instruction(
            "crates/ag-sync/src/mcp/prompt.rs",
            RUN_WORKER,
            &prompts(RUN_WORKER, Some(&worker)),
        ),
        instruction(
            "crates/ag-sync/src/mcp/prompt.rs",
            WORK_TASKS,
            &prompts(WORK_TASKS, Some(&work)),
        ),
        Discovered {
            sha256: inventory::digest(closing_check::brief(1).as_bytes()),
            source: CLOSING_CHECK.to_owned(),
        },
        Discovered {
            sha256: inventory::digest(change_briefs().as_bytes()),
            source: CHANGED_DECISION.to_owned(),
        },
    ];
    found.extend(tool::tools(DEFAULT_PLANNER_MODEL).iter().map(|tool| {
        instruction(
            "crates/ag-sync/src/mcp/tool.rs",
            tool.name.as_ref(),
            &canonical(tool),
        )
    }));

    found
}

/// The file that writes the answers and refusals, which the inventory lists
/// as a whole.
const ANSWERS: &str = "crates/ag-sync/src/mcp/render.rs";

/// Returns what is wrong with the entries of `inventory` that name this
/// crate's runtime instructions, compared with `found`.
fn problems(inventory: &Inventory, found: &[Discovered]) -> Vec<String> {
    let names = case_names();
    let mine = Inventory {
        entries: inventory
            .entries
            .iter()
            .filter(|entry| {
                [CLOSING_CHECK, CHANGED_DECISION].contains(&entry.source.as_str())
                    || entry.source.starts_with(CRATE) && entry.source.contains(".rs")
            })
            .cloned()
            .collect(),
    };
    let mut found = found.to_vec();
    found.push(Discovered {
        sha256: inventory::digest(include_bytes!("render.rs")),
        source: ANSWERS.to_owned(),
    });

    inventory::check(&mine, &found, &names).problems
}

#[test]
fn every_runtime_instruction_is_listed_in_the_inventory_with_its_current_hash() {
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
fn the_inventory_lists_the_instructions_tools_prompt_and_reach_lines() {
    // Arrange
    let found = runtime_instructions();

    // Act
    let sources: Vec<&str> = found.iter().map(|item| item.source.as_str()).collect();

    // Assert
    assert_eq!(sources.len(), 9 + tool::tools(DEFAULT_PLANNER_MODEL).len());
    for source in [
        "crates/ag-sync/src/mcp/server.rs#instructions",
        "crates/ag-sync/src/mcp/render.rs#reach",
        "crates/ag-sync/src/mcp/prompt.rs#plan_goal",
        "crates/ag-sync/src/mcp/prompt.rs#setup_repository",
        "crates/ag-sync/src/mcp/prompt.rs#import_issues",
        "crates/ag-sync/src/mcp/prompt.rs#run_worker",
        "crates/ag-sync/src/mcp/prompt.rs#work_tasks",
        CLOSING_CHECK,
        CHANGED_DECISION,
        "crates/ag-sync/src/mcp/tool.rs#claim_task",
    ] {
        assert!(sources.contains(&source), "{source}");
    }
}

#[test]
fn a_runtime_instruction_missing_from_the_inventory_fails_the_check() {
    // Arrange
    let mut inventory = read_inventory();
    inventory
        .entries
        .retain(|entry| entry.source != "crates/ag-sync/src/mcp/tool.rs#claim_task");

    // Act
    let problems = problems(&inventory, &runtime_instructions());

    // Assert
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].starts_with(
            "`crates/ag-sync/src/mcp/tool.rs#claim_task` is an instruction missing from the \
             inventory"
        ),
        "{}",
        problems[0]
    );
}

#[test]
fn an_edited_runtime_instruction_fails_the_check_with_its_new_hash() {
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
        problems[0]
            .starts_with("`crates/ag-sync/src/mcp/server.rs#instructions` changed since entry "),
        "{}",
        problems[0]
    );
    assert!(problems[0].ends_with(&edited), "{}", problems[0]);
}

#[test]
fn a_runtime_entry_for_an_instruction_the_server_no_longer_builds_fails_the_check() {
    // Arrange
    let inventory = read_inventory();
    let mut found = runtime_instructions();
    found.retain(|item| item.source != "crates/ag-sync/src/mcp/tool.rs#claim_task");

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
