//! Harness instruction-file tests: startup files in the system prompt and
//! folder files attached to file `read` and `write` results.

use std::collections::VecDeque;
use std::fs;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

use super::support::{model, object_schema, response_without_metadata};
use crate::context::ContextBudget;
use crate::context_budget_fixture::unbounded_context_budget;
use crate::harness::Harness;
use crate::instruction::InstructionFiles;
use crate::model::{MockModel, ModelMessage, ModelRequest, ModelResponse};
use crate::repository::Repository;
use crate::store::MemoryStore;
use crate::tool::{ToolCall, ToolSet};

#[tokio::test]
async fn new_session_stores_global_and_root_instruction_files_after_its_system_prompt() {
    // Arrange
    let global = tempdir().expect("global directory");
    fs::write(global.path().join("AGENTS.md"), "Global rule\n").expect("global file");
    let (_directory, root) = repository(&[("AGENTS.md", "Root rule\n")]);
    let (model, requests) = scripted_model(vec![output(), output()]);
    let harness = Harness::new(model, unbounded_context_budget())
        .store(Arc::new(MemoryStore::new()))
        .repository(Repository::fixture(&root))
        .instruction_files(
            InstructionFiles::default().with_global(global.path().join("AGENTS.md")),
        );
    let mut session = harness
        .session("instructed", object_schema())
        .system_prompt("Host prompt")
        .create()
        .await
        .expect("session should be created");
    session.send("first").await.expect("first turn");
    fs::write(root.join("AGENTS.md"), "Changed rule\n").expect("changed root file");

    // Act
    let mut resumed = harness
        .resume("instructed")
        .await
        .expect("session should resume");
    resumed.send("second").await.expect("second turn");

    // Assert
    let requests = requests.lock().expect("requests lock");
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        let system_prompt = system_prompt(request).expect("request should open with it");
        assert!(system_prompt.starts_with("Host prompt\n\n# Instruction files\n\n"));
        assert!(
            system_prompt.ends_with(
                "\n\n## Global instructions\n\nGlobal rule\n\n## `AGENTS.md`\n\nRoot rule"
            )
        );
    }
}

#[tokio::test]
async fn one_shot_turn_sends_root_claude_file_when_no_agents_file_exists() {
    // Arrange
    let (_directory, root) = repository(&[("CLAUDE.md", "Claude rule")]);
    let (mut model, requests) = scripted_model(vec![output()]);
    model.expect_profile().return_const(None);
    let harness = Harness::builder()
        .model(Arc::new(model))
        .context_budget(unbounded_context_budget())
        .repository(Repository::fixture(&root))
        .instruction_files(InstructionFiles::default())
        .build()
        .expect("harness should build");

    // Act
    harness
        .run_once("reply", object_schema())
        .await
        .expect("one-shot turn");

    // Assert
    let requests = requests.lock().expect("requests lock");
    let system_prompt = system_prompt(&requests[0]).expect("request should open with it");
    assert!(system_prompt.starts_with("# Instruction files\n\n"));
    assert!(system_prompt.ends_with("\n\n## `CLAUDE.md`\n\nClaude rule"));
}

#[tokio::test]
async fn one_shot_turn_without_repository_or_global_file_sends_no_system_prompt() {
    // Arrange
    let (model, requests) = scripted_model(vec![output()]);
    let harness = Harness::new(model, unbounded_context_budget())
        .instruction_files(InstructionFiles::default());

    // Act
    harness
        .run_once("reply", object_schema())
        .await
        .expect("one-shot turn");

    // Assert
    let requests = requests.lock().expect("requests lock");
    assert!(matches!(
        requests[0].messages(),
        [ModelMessage::User(prompt)] if prompt == "reply"
    ));
}

#[tokio::test]
async fn file_reads_and_writes_carry_each_folder_instruction_file_once() {
    // Arrange
    let (_directory, root) = repository(&[
        ("crates/AGENTS.md", "Crates rule"),
        ("crates/app/AGENTS.md", "App rule"),
        ("crates/app/Cargo.toml", "[package]\n"),
        ("crates/app/src/lib.rs", "fn old() {}\n"),
        ("docs/AGENTS.md", "Docs rule"),
        ("docs/guide.md", "Guide\n"),
        ("README.md", "Readme\n"),
    ]);
    let (model, requests) = scripted_model(vec![
        ModelResponse::ToolCall(call(
            "write",
            "write",
            &json!({
                "path": "crates/app/src/lib.rs",
                "patch": "--- a/crates/app/src/lib.rs\n+++ b/crates/app/src/lib.rs\n@@ -1 +1 @@\n-fn old() {}\n+fn new() {}\n",
            }),
        )),
        ModelResponse::ToolCalls(vec![
            call(
                "manifest",
                "read",
                &json!({"path": "crates/app/Cargo.toml"}),
            ),
            call("missing", "read", &json!({"path": "docs/missing.md"})),
            call("readme", "read", &json!({"path": "README.md"})),
        ]),
        ModelResponse::ToolCall(call("guide", "read", &json!({"path": "docs/guide.md"}))),
        output(),
    ]);
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture(&root))
        .tools(ToolSet::empty().with_read().with_write())
        .instruction_files(InstructionFiles::default());

    // Act
    harness
        .run_once("edit the app", object_schema())
        .await
        .expect("turn should finish");

    // Assert
    let requests = requests.lock().expect("requests lock");
    let last = requests.last().expect("final request");
    let heading = system_prompt(last).expect("request should open with the heading");
    assert!(heading.starts_with("# Instruction files"));
    assert!(!heading.contains("## "));
    assert_eq!(
        attached_files(last, "write"),
        Some(json!([
            {"content": "Crates rule", "path": "crates/AGENTS.md"},
            {"content": "App rule", "path": "crates/app/AGENTS.md"},
        ]))
    );
    assert_eq!(attached_files(last, "manifest"), None);
    assert_eq!(attached_files(last, "missing"), None);
    assert_eq!(attached_files(last, "readme"), None);
    assert_eq!(
        attached_files(last, "guide"),
        Some(json!([{"content": "Docs rule", "path": "docs/AGENTS.md"}]))
    );
    assert_eq!(
        fs::read_to_string(root.join("crates/app/src/lib.rs")).expect("written file"),
        "fn new() {}\n"
    );
}

#[tokio::test]
async fn absolute_path_read_carries_the_folder_instruction_files_of_its_resolved_path() {
    // Arrange
    let (_directory, root) = repository(&[
        ("crates/AGENTS.md", "Crates rule"),
        ("crates/app/src/lib.rs", "fn main() {}\n"),
    ]);
    let absolute = root.join("crates/app/src/lib.rs");
    let absolute = absolute.to_str().expect("UTF-8 repository path");
    let (model, requests) = scripted_model(vec![
        ModelResponse::ToolCall(call("absolute", "read", &json!({"path": absolute}))),
        output(),
    ]);
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture(&root))
        .tools(ToolSet::empty().with_read())
        .instruction_files(InstructionFiles::default());

    // Act
    harness
        .run_once("read the library", object_schema())
        .await
        .expect("turn should finish");

    // Assert
    let requests = requests.lock().expect("requests lock");
    let last = requests.last().expect("final request");
    assert_eq!(
        attached_files(last, "absolute"),
        Some(json!([{"content": "Crates rule", "path": "crates/AGENTS.md"}]))
    );
}

#[tokio::test]
async fn folder_instruction_file_waits_while_the_result_share_cannot_hold_it() {
    // Arrange
    let large_rule = "Keep every rule. ".repeat(1_500);
    let (_directory, root) = repository(&[
        ("crates/AGENTS.md", large_rule.as_str()),
        ("crates/lib.rs", "fn main() {}\n"),
    ]);
    let (model, requests) = scripted_model(vec![
        ModelResponse::ToolCall(call("small", "read", &json!({"path": "crates/lib.rs"}))),
        output(),
    ]);
    let budget = ContextBudget::new(NonZeroU64::new(20_000).expect("nonzero budget"));
    let harness = Harness::new(model, budget)
        .repository(Repository::fixture(&root))
        .tools(ToolSet::empty().with_read())
        .instruction_files(InstructionFiles::default());

    // Act
    harness
        .run_once("read the library", object_schema())
        .await
        .expect("turn should finish");

    // Assert
    let requests = requests.lock().expect("requests lock");
    let last = requests.last().expect("final request");
    assert_eq!(attached_files(last, "small"), None);
    assert!(result(last, "small").contains("fn main() {}"));
}

/// Returns a temporary repository holding `files`, with its canonical root.
fn repository(files: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let directory = tempdir().expect("repository directory");
    let root = directory
        .path()
        .canonicalize()
        .expect("canonical repository root");
    for (path, content) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap_or(Path::new("/"))).expect("parent folder");
        fs::write(path, content).expect("repository file");
    }

    (directory, root)
}

/// Returns a model answering with `responses` in order, and the requests it
/// received.
fn scripted_model(responses: Vec<ModelResponse>) -> (MockModel, Arc<Mutex<Vec<ModelRequest>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    let times = responses.len();
    let responses = Mutex::new(VecDeque::from(responses));
    let mut model = model();
    model
        .expect_complete()
        .times(times)
        .returning(move |request| {
            recorded.lock().expect("requests lock").push(request);
            let response = responses
                .lock()
                .expect("responses lock")
                .pop_front()
                .expect("scripted response");

            Ok(response_without_metadata(response))
        });

    (model, requests)
}

fn output() -> ModelResponse {
    ModelResponse::Output(json!({"summary": "done"}))
}

fn call(id: &str, name: &str, arguments: &Value) -> ToolCall {
    ToolCall::from_json(id.to_string(), name, &arguments.to_string(), None)
        .expect("tool call should decode")
}

/// Returns the system prompt `request` opens with, if any.
fn system_prompt(request: &ModelRequest) -> Option<&str> {
    match request.messages().first() {
        Some(ModelMessage::System(system_prompt)) => Some(system_prompt),
        _ => None,
    }
}

/// Returns the result content of call `call_id` in `request`.
fn result<'a>(request: &'a ModelRequest, call_id: &str) -> &'a str {
    request
        .messages()
        .iter()
        .find_map(|message| match message {
            ModelMessage::ToolResult {
                call_id: id,
                content,
                ..
            } if id == call_id => Some(content.as_str()),
            _ => None,
        })
        .expect("request should carry the call's result")
}

/// Returns the instruction files the result of call `call_id` carries.
fn attached_files(request: &ModelRequest, call_id: &str) -> Option<Value> {
    let result =
        serde_json::from_str::<Value>(result(request, call_id)).expect("result should be JSON");

    result.get("instruction_files").cloned()
}
