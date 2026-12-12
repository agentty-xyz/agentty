//! Deterministic checks of the `turn_trace` case's scoring.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::answer::{self, Answer, DeclaredItem};
use crate::case::{CASES, Case, RunOutcome};

/// Returns the `turn_trace` case.
fn turn_trace() -> Option<&'static Case> {
    CASES.iter().find(|case| case.name == "turn_trace")
}

/// Scores `run` as the `turn_trace` case does.
fn score(run: &RunOutcome) -> Result<(), String> {
    let case = turn_trace().ok_or("there is no turn_trace case")?;

    (case.score)(run)
}

/// Returns this checkout's expected `turn_trace` answer, or `None` in a
/// scratch clone, which holds no expected answers; the `live_benchmark_clone`
/// test fails any other checkout without them.
fn expected() -> Result<Option<Answer>, String> {
    let Some(mut answers) = answer::load()? else {
        return Ok(None);
    };

    answers
        .remove("turn_trace")
        .map(Some)
        .ok_or_else(|| "this checkout has no expected answer for `turn_trace`".to_string())
}

/// Returns this checkout, which declares every expected item.
fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Returns an answer naming each of `items` with its file as an absolute
/// path in backticks, as a model may write it.
fn answer_naming(items: &[DeclaredItem]) -> String {
    items
        .iter()
        .map(|item| format!("{} in `/scratch/project/{}`", item.name(), item.file))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Returns a run in `project`, scored against `expected`, that reached
/// review with `answer` and `changed_files` changed files.
fn reviewed_run(
    project: &Path,
    expected: Option<Answer>,
    answer: &str,
    changed_files: u64,
) -> RunOutcome {
    RunOutcome {
        answer: expected,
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
fn passes_an_answer_naming_every_item_and_file_declared_in_this_checkout() -> Result<(), String> {
    // Arrange
    let Some(expected) = expected()? else {
        return Ok(());
    };
    let answer = answer_naming(&expected.items);
    let run = reviewed_run(&checkout(), Some(expected), &answer, 0);

    // Act
    let result = score(&run);

    // Assert
    assert_eq!(result, Ok(()));

    Ok(())
}

#[test]
fn reports_every_name_and_file_the_answer_lacks() -> Result<(), String> {
    // Arrange
    let Some(expected) = expected()? else {
        return Ok(());
    };
    let [named @ .., unlocated, unnamed] = expected.items.as_slice() else {
        return Err("the case expects fewer than two items".to_string());
    };
    let answer = format!("{}\n{}", answer_naming(named), unlocated.name());
    let detail = format!(
        "the answer does not name `{}`, `{}`, `{}`",
        unlocated.file,
        unnamed.name(),
        unnamed.file
    );
    let run = reviewed_run(&checkout(), Some(expected.clone()), &answer, 0);

    // Act
    let result = score(&run);

    // Assert
    assert_eq!(result, Err(detail));

    Ok(())
}

#[test]
fn fails_an_answer_that_names_every_item_without_its_file() -> Result<(), String> {
    // Arrange
    let Some(expected) = expected()? else {
        return Ok(());
    };
    let answer = expected
        .items
        .iter()
        .map(DeclaredItem::name)
        .collect::<Vec<_>>()
        .join(", ");
    let run = reviewed_run(&checkout(), Some(expected.clone()), &answer, 0);

    // Act
    let detail = score(&run).expect_err("an answer without files");

    // Assert
    for item in &expected.items {
        assert!(detail.contains(&item.file), "{detail}");
        assert!(!detail.contains(item.name()), "{detail}");
    }

    Ok(())
}

#[test]
fn fails_a_run_that_changed_files() -> Result<(), String> {
    // Arrange
    let Some(expected) = expected()? else {
        return Ok(());
    };
    let answer = answer_naming(&expected.items);
    let run = reviewed_run(&checkout(), Some(expected), &answer, 1);

    // Act
    let result = score(&run);

    // Assert
    assert_eq!(
        result,
        Err("expected no changed files, got Some(1)".to_string())
    );

    Ok(())
}

#[test]
fn reports_the_case_as_stale_when_the_revision_lacks_an_item() -> Result<(), String> {
    // Arrange
    let Some(expected) = expected()? else {
        return Ok(());
    };
    let project = tempfile::tempdir().expect("a scratch directory");
    let answer = answer_naming(&expected.items);
    let run = reviewed_run(project.path(), Some(expected.clone()), &answer, 0);

    // Act
    let detail = score(&run).expect_err("a stale case");

    // Assert
    assert!(detail.starts_with("the case is stale: "), "{detail}");
    for item in &expected.items {
        assert!(detail.contains(item.name()), "{detail}");
        assert!(detail.contains(&item.file), "{detail}");
    }

    Ok(())
}

#[test]
fn fails_a_run_of_a_revision_without_an_expected_answer() {
    // Arrange
    let run = reviewed_run(&checkout(), None, "", 0);

    // Act
    let result = score(&run);

    // Assert
    assert_eq!(
        result,
        Err("the cloned revision has no expected answer for `turn_trace`".to_string())
    );
}

#[test]
fn prompt_names_no_expected_item_or_file() -> Result<(), String> {
    // Arrange
    let Some(expected) = expected()? else {
        return Ok(());
    };
    let prompt = turn_trace().expect("the turn_trace case").prompt;

    // Act
    let leaked = expected
        .items
        .iter()
        .flat_map(|item| [item.name(), item.file.as_str()])
        .filter(|text| prompt.contains(text))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(leaked, Vec::<&str>::new());

    Ok(())
}
