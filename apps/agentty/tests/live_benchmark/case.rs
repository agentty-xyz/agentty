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
    /// The scratch clone's own checkout, which stays at the benchmarked
    /// revision.
    pub(crate) project: PathBuf,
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

/// One item the `turn_trace` answer must name with its file.
pub(crate) struct TraceItem {
    /// File of the benchmarked revision that holds the declaration, relative
    /// to the repository.
    pub(crate) file: &'static str,
    /// Declaration of the item without its visibility, ending in its name.
    declaration: &'static str,
}

impl TraceItem {
    /// Returns the item's name, the last word of its declaration.
    pub(crate) fn name(&self) -> &'static str {
        self.declaration
            .rsplit(' ')
            .next()
            .unwrap_or(self.declaration)
    }

    /// Returns whether `project` still declares the item in its file.
    fn is_declared(&self, project: &Path) -> bool {
        std::fs::read_to_string(project.join(self.file))
            .is_ok_and(|contents| contents.contains(self.declaration))
    }
}

/// The items of the `turn_trace` prompt, in its order. Each was verified by
/// reading the code that hands a session turn to the next crate:
///
/// 1. `SessionRunClient::submit` in `ag-worker` awaits a permit and then calls
///    `SessionRuntime::run_turn`.
/// 2. That permit comes from `SessionAdmission::acquire` in `ag-scheduler`, the
///    type of the client's `session_admission` field.
/// 3. `RuntimeFactory::session` in `ag-runtime` builds the `SessionRuntime`
///    from `ag_agent::create_agent_channel`.
/// 4. `create_agent_channel` returns a `NativeAgentChannel` for the native
///    transport; its `AgentChannel::run_turn` starts the run on an
///    `ag_harness::Session`.
/// 5. `ModelClient::complete` in `ag-harness` builds the router request with
///    `to_router_request` and passes it to `Router::execute_streamed` or
///    `Router::execute`.
/// 6. `Router::execute_routed` in `ag-router` hands a
///    `WireProtocol::AnthropicMessages` request to
///    `AnthropicBackend::generate`.
pub(crate) const TURN_TRACE_ITEMS: [TraceItem; 6] = [
    TraceItem {
        declaration: "struct SessionRunClient",
        file: "crates/ag-worker/src/turn.rs",
    },
    TraceItem {
        declaration: "struct SessionAdmission",
        file: "crates/ag-scheduler/src/admission.rs",
    },
    TraceItem {
        declaration: "fn create_agent_channel",
        file: "crates/ag-agent/src/channel/factory.rs",
    },
    TraceItem {
        declaration: "struct NativeAgentChannel",
        file: "crates/ag-agent/src/channel/native.rs",
    },
    TraceItem {
        declaration: "struct ModelClient",
        file: "crates/ag-harness/src/model.rs",
    },
    TraceItem {
        declaration: "struct AnthropicBackend",
        file: "crates/ag-router/src/anthropic.rs",
    },
];

/// Every case, in the order runs go through them.
pub(crate) const CASES: [Case; 4] = [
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
    Case {
        name: "turn_trace",
        prompt: "Trace one session turn that runs on Agentty's native Harness backend with an \
                 Anthropic model, from the run worker down to the request sent to the provider. \
                 Do not change any files. Answer with the exact Rust name of each of these six \
                 items and the path of the file that declares it, relative to the repository \
                 root: (1) the run worker's type whose `submit` method runs a session turn; (2) \
                 the scheduler type that method waits on for a turn slot before the turn starts; \
                 (3) the function the agent runtime calls to choose the adapter for the session's \
                 agent kind; (4) the adapter type that function returns for the native Harness \
                 backend; (5) the harness struct that converts a model request into the router's \
                 request and sends it through the router; (6) the router's backend struct for the \
                 Anthropic Messages wire protocol.",
        score: score_turn_trace,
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

/// Passes a run that reached review without changes and whose answer holds
/// the name and the repository-relative file path of every item of
/// [`TURN_TRACE_ITEMS`], and fails every run as stale when the benchmarked
/// revision no longer declares one of them.
fn score_turn_trace(run: &RunOutcome) -> Result<(), String> {
    let stale = TURN_TRACE_ITEMS
        .iter()
        .filter(|item| !item.is_declared(&run.project))
        .map(|item| format!("`{}` in {}", item.declaration, item.file))
        .collect::<Vec<_>>();
    if !stale.is_empty() {
        return Err(format!(
            "the case is stale: the benchmarked revision does not declare {}",
            stale.join(", ")
        ));
    }
    expect_outcome(run, 0, "review")?;
    expect_unchanged(run)?;
    let answer = run.summary["answer"].as_str().unwrap_or_default();
    let missing = TURN_TRACE_ITEMS
        .iter()
        .flat_map(|item| [item.name(), item.file])
        .filter(|expected| !answer.contains(expected))
        .map(|expected| format!("`{expected}`"))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(format!("the answer does not name {}", missing.join(", ")));
    }

    Ok(())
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
