//! Deterministic checks of the `turn_trace` case's scoring.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::case::{CASES, Case, RunOutcome, TURN_TRACE_ITEMS, TraceItem};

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

/// Returns an answer naming each of `items` with its file as an absolute
/// path in backticks, as a model may write it.
fn answer_naming(items: &[TraceItem]) -> String {
    items
        .iter()
        .map(|item| format!("{} in `/scratch/project/{}`", item.name(), item.file))
        .collect::<Vec<_>>()
        .join("\n")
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
fn passes_an_answer_naming_every_item_and_file_declared_in_this_checkout() {
    // Arrange
    let answer = answer_naming(&TURN_TRACE_ITEMS);
    let run = reviewed_run(&checkout(), &answer, 0);

    // Act
    let result = score(&run);

    // Assert
    assert_eq!(result, Ok(()));
}

#[test]
fn reports_every_name_and_file_the_answer_lacks() {
    // Arrange
    let [.., unlocated, unnamed] = &TURN_TRACE_ITEMS;
    let answer = format!(
        "{}\n{}",
        answer_naming(&TURN_TRACE_ITEMS[..4]),
        unlocated.name()
    );
    let run = reviewed_run(&checkout(), &answer, 0);

    // Act
    let result = score(&run);

    // Assert
    assert_eq!(
        result,
        Err(format!(
            "the answer does not name `{}`, `{}`, `{}`",
            unlocated.file,
            unnamed.name(),
            unnamed.file
        ))
    );
}

#[test]
fn fails_an_answer_that_names_every_item_without_its_file() {
    // Arrange
    let answer = TURN_TRACE_ITEMS
        .iter()
        .map(TraceItem::name)
        .collect::<Vec<_>>()
        .join(", ");
    let run = reviewed_run(&checkout(), &answer, 0);

    // Act
    let detail = score(&run).expect_err("an answer without files");

    // Assert
    for item in &TURN_TRACE_ITEMS {
        assert!(detail.contains(item.file), "{detail}");
        assert!(!detail.contains(item.name()), "{detail}");
    }
}

#[test]
fn fails_a_run_that_changed_files() {
    // Arrange
    let answer = answer_naming(&TURN_TRACE_ITEMS);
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
    let answer = answer_naming(&TURN_TRACE_ITEMS);
    let run = reviewed_run(project.path(), &answer, 0);

    // Act
    let detail = score(&run).expect_err("a stale case");

    // Assert
    assert!(detail.starts_with("the case is stale: "), "{detail}");
    for item in &TURN_TRACE_ITEMS {
        assert!(detail.contains(item.name()), "{detail}");
        assert!(detail.contains(item.file), "{detail}");
    }
}

#[test]
fn prompt_names_no_expected_item_or_file() {
    // Arrange
    let prompt = turn_trace().expect("the turn_trace case").prompt;

    // Act
    let leaked = TURN_TRACE_ITEMS
        .iter()
        .flat_map(|item| [item.name(), item.file])
        .filter(|expected| prompt.contains(expected))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(leaked, Vec::<&str>::new());
}
