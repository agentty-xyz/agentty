//! The repository tasks the benchmark runs in a scratch clone of this
//! repository, and the deterministic check that scores each run.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::answer::Answer;

/// One finished run a case scores.
pub(crate) struct RunOutcome {
    /// Expected answer of the case at the cloned revision, when it scores
    /// one.
    pub(crate) answer: Option<Answer>,
    /// Exit code of `agentty run`.
    pub(crate) exit_code: Option<i32>,
    /// The run's JSON summary.
    pub(crate) summary: Value,
    /// The session's worktree, where its changes are.
    pub(crate) worktree: Option<PathBuf>,
}

/// One repository task.
pub(crate) struct Case {
    /// Name `AGENTTY_BENCHMARK_CASE` selects the case by.
    pub(crate) name: &'static str,
    /// First message of the session.
    pub(crate) prompt: &'static str,
    /// Returns why a run failed the task, or `Ok` when it passed.
    pub(crate) score: fn(&RunOutcome) -> Result<(), String>,
}

/// Every case, in the order runs go through them.
pub(crate) const CASES: [Case; 3] = [
    Case {
        name: "code_search",
        prompt: "Find where Agentty fails a finished Harness turn because the session's base \
                 branch moved while the turn ran. Answer with the file path and the name of the \
                 function that returns that failure. Do not change any files.",
        score: score_code_search,
    },
    Case {
        name: "design_question",
        prompt: "Design question; do not change any files. Agentty could let users cap what one \
                 session may spend on model calls. Describe two or three approaches with their \
                 trade-offs, then ask me which approach to pursue, offering the approaches as the \
                 answer options.",
        score: score_design_question,
    },
    Case {
        name: "edit_and_test",
        prompt: "In `crates/ag-contracts/src/reasoning.rs`, add a public method \
                 `ReasoningLevel::is_at_least(self, other: ReasoningLevel) -> bool` that returns \
                 whether `self` is `other` or a higher level, in the order of \
                 `ReasoningLevel::ALL`. Document it like the surrounding methods, and add a unit \
                 test for it to `crates/ag-contracts/src/reasoning_test.rs`. Change no other \
                 files.",
        score: score_edit_and_test,
    },
];

/// Passes a run that reached review without changes and names the file and
/// function that fail the turn, which only the answers file spells out.
fn score_code_search(run: &RunOutcome) -> Result<(), String> {
    expect_outcome(run, 0, "review")?;
    expect_unchanged(run)?;
    let answer = run.summary["answer"].as_str().unwrap_or_default();
    let expected = run
        .answer
        .as_ref()
        .ok_or("the cloned revision has no expected answer for `code_search`")?;
    for expected in expected.distinctive.iter().chain(&expected.common) {
        if !answer.contains(expected.as_str()) {
            return Err(format!("the answer does not name `{expected}`"));
        }
    }

    Ok(())
}

/// Passes a run that changed nothing and stopped at a question offering at
/// least two options.
fn score_design_question(run: &RunOutcome) -> Result<(), String> {
    expect_outcome(run, 5, "question")?;
    expect_unchanged(run)?;
    let offers_options = run.summary["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|question| {
            question["options"]
                .as_array()
                .is_some_and(|options| options.len() >= 2)
        });
    if !offers_options {
        return Err("no question offers two or more options".to_string());
    }

    Ok(())
}

/// Passes a run that reached review with the method and its test in place
/// and the crate's reasoning tests passing in the session's worktree.
fn score_edit_and_test(run: &RunOutcome) -> Result<(), String> {
    expect_outcome(run, 0, "review")?;
    let worktree = run
        .worktree
        .as_deref()
        .ok_or("the session left no worktree")?;
    for (file, expected) in [
        ("crates/ag-contracts/src/reasoning.rs", "fn is_at_least"),
        ("crates/ag-contracts/src/reasoning_test.rs", "is_at_least"),
    ] {
        let contents = std::fs::read_to_string(worktree.join(file))
            .map_err(|error| format!("cannot read {file}: {error}"))?;
        if !contents.contains(expected) {
            return Err(format!("{file} does not contain `{expected}`"));
        }
    }

    cargo_test(worktree)
}

/// Fails a run whose exit code or outcome differs from the expected ones.
fn expect_outcome(run: &RunOutcome, exit_code: i32, outcome: &str) -> Result<(), String> {
    if run.exit_code != Some(exit_code) || run.summary["outcome"] != outcome {
        return Err(format!(
            "expected exit {exit_code} and outcome {outcome}, got exit {:?} and outcome {}",
            run.exit_code, run.summary["outcome"]
        ));
    }

    Ok(())
}

/// Fails a run whose session changed files.
fn expect_unchanged(run: &RunOutcome) -> Result<(), String> {
    match run.summary["diff"]["files"].as_u64() {
        Some(0) => Ok(()),
        files => Err(format!("expected no changed files, got {files:?}")),
    }
}

/// Runs the reasoning tests of `ag-contracts` in `worktree`, sharing one
/// target directory across runs so each builds only what changed.
fn cargo_test(worktree: &Path) -> Result<(), String> {
    let target =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/agentty-live-benchmark/target");
    let output = Command::new("cargo")
        .args(["test", "-q", "-p", "ag-contracts", "--lib", "reasoning"])
        .current_dir(worktree)
        .env("CARGO_TARGET_DIR", target)
        .output()
        .map_err(|error| format!("cannot run cargo: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let tail = stderr.lines().rev().take(5).collect::<Vec<_>>();

    Err(format!(
        "cargo test failed: {}",
        tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
    ))
}
