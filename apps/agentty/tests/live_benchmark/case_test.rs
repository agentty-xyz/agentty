//! Deterministic checks of the `turn_trace` case's scoring.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::case::{CASES, Case, RunOutcome};

/// Every name the `turn_trace` answer must contain.
const TRACE_NAMES: [&str; 6] = [
    "SessionRunClient",
    "SessionAdmission",
    "create_agent_channel",
    "NativeAgentChannel",
    "ModelClient",
    "AnthropicBackend",
];

/// Returns the `turn_trace` case.
fn turn_trace() -> Option<&'static Case> {
    CASES.iter().find(|case| case.name == "turn_trace")
}

/// Scores `run` as the `turn_trace` case does.
fn score(run: &RunOutcome) -> Result<(), String> {
    let case = turn_trace().ok_or("there is no turn_trace case")?;

    (case.score)(run)
}

/// Returns this checkout, which declares every expected item.
fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Returns a run in `project` that reached review with `answer` and
/// `changed_files` changed files.
fn reviewed_run(project: &Path, answer: &str, changed_files: u64) -> RunOutcome {
    RunOutcome {
        answer: None,
        exit_code: Some(0),
        project: project.to_path_buf(),
        summary: json!({
            "answer": answer,
            "diff": {"files": changed_files},
            "outcome": "review",
        }),
        worktree: None,
    }
}

#[test]
fn passes_an_answer_naming_every_item_declared_in_this_checkout() {
    // Arrange
    let answer = TRACE_NAMES.join(", ");
    let run = reviewed_run(&checkout(), &answer, 0);

    // Act
    let result = score(&run);

    // Assert
    assert_eq!(result, Ok(()));
}

#[test]
fn reports_every_item_the_answer_does_not_name() {
    // Arrange
    let answer = TRACE_NAMES[..4].join(", ");
    let run = reviewed_run(&checkout(), &answer, 0);

    // Act
    let result = score(&run);

    // Assert
    assert_eq!(
        result,
        Err("the answer does not name 2 of 6 items: `ModelClient`, `AnthropicBackend`".to_string())
    );
}

#[test]
fn fails_a_run_that_changed_files() {
    // Arrange
    let answer = TRACE_NAMES.join(", ");
    let run = reviewed_run(&checkout(), &answer, 1);

    // Act
    let result = score(&run);

    // Assert
    assert_eq!(
        result,
        Err("expected no changed files, got Some(1)".to_string())
    );
}

#[test]
fn reports_the_case_as_stale_when_the_revision_lacks_an_item() {
    // Arrange
    let project = tempfile::tempdir().expect("a scratch directory");
    let answer = TRACE_NAMES.join(", ");
    let run = reviewed_run(project.path(), &answer, 0);

    // Act
    let detail = score(&run).expect_err("a stale case");

    // Assert
    assert!(detail.starts_with("the case is stale: "), "{detail}");
    assert!(
        detail.contains("`struct AnthropicBackend` in crates/ag-router/src/anthropic.rs"),
        "{detail}"
    );
}

#[test]
fn prompt_names_no_expected_item() {
    // Arrange
    let prompt = turn_trace().expect("the turn_trace case").prompt;

    // Act
    let leaked = TRACE_NAMES
        .into_iter()
        .filter(|name| prompt.contains(name))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(leaked, Vec::<&str>::new());
}
