//! Shared agent-assistance helpers for commit/rebase recovery loops.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ag_contracts::UsagePurpose;
use ag_git::{CommitHookRunner, GitClient};
use ag_worker::RunClient;
use tokio::sync::mpsc;

use crate::app::AppEvent;
use crate::app::node_commit::NodeCommitSteps;
use crate::app::service::{HarnessModels, SessionUpdateVersionMap};
use crate::app::session::{RunAgentAssistTaskInput, SessionError, SessionTaskService};
use crate::domain::agent::{AgentKind, AgentSelection};
use crate::domain::session_message::SessionTranscript;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::infra::db::AppRepositories;

/// Policy knobs controlling one assisted recovery loop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct AssistPolicy {
    /// Maximum number of assist attempts before hard failure.
    pub(super) max_attempts: usize,
    /// Maximum identical-failure streak tolerated before fail-fast.
    pub(super) max_identical_failure_streak: usize,
}

/// Shared context required to execute one assistance attempt.
pub(super) struct AssistContext {
    /// App event sender used to update UI progress/output state.
    pub(super) app_event_tx: mpsc::UnboundedSender<AppEvent>,
    /// Locally installed agent CLIs that utility prompts may target.
    pub(super) available_agent_kinds: Arc<[AgentKind]>,
    /// Session PID slot for CLI cancellation or retained app-server accounting.
    pub(super) child_pid: Arc<Mutex<Option<u32>>>,
    /// Runs the repository's commit hooks inside the session sandbox.
    pub(super) commit_hooks: Arc<dyn CommitHookRunner>,
    /// Repository bundle used for session persistence updates.
    pub(super) db: AppRepositories,
    /// Session worktree folder where git/agent commands run.
    pub(super) folder: PathBuf,
    /// Git boundary used for commit/rebase operations.
    pub(super) git_client: Arc<dyn GitClient>,
    /// Harness models a Fast default naming one needs ready before utility
    /// prompts use it.
    pub(super) harness_models: HarnessModels,
    /// Session identifier receiving assist output updates.
    pub(super) id: String,
    /// Where a graph node's commit reports its steps instead of the session
    /// transcript; `None` for the session's own work.
    pub(super) node_commit: Option<NodeCommitSteps>,
    /// Provider-neutral boundary for isolated structured assist prompts.
    pub(super) run_client: Arc<dyn RunClient>,
    /// Agent/model selection used when invoking agent-assisted recovery.
    pub(super) session_agent: AgentSelection,
    /// Per-app session update versions shared with the main runtime.
    pub(super) session_update_versions: SessionUpdateVersionMap,
    /// Shared typed transcript snapshot mirrored to the render layer.
    pub(super) transcript: Arc<Mutex<SessionTranscript>>,
}

/// Tracks repeated identical failures to stop non-progressing assist loops.
pub(super) struct FailureTracker {
    max_identical_failure_streak: usize,
    previous_fingerprint: String,
    streak: usize,
}

impl FailureTracker {
    /// Creates a tracker with a maximum allowed identical-failure streak.
    pub(super) fn new(max_identical_failure_streak: usize) -> Self {
        Self {
            max_identical_failure_streak,
            previous_fingerprint: String::new(),
            streak: 0,
        }
    }

    /// Records one failure fingerprint and returns `true` when the
    /// identical-failure streak exceeded the configured limit.
    pub(super) fn observe(&mut self, fingerprint: &str) -> bool {
        let normalized_fingerprint = failure_fingerprint(fingerprint);
        if normalized_fingerprint.is_empty() {
            self.previous_fingerprint.clear();
            self.streak = 0;

            return false;
        }

        if self.previous_fingerprint == normalized_fingerprint {
            self.streak += 1;
        } else {
            self.previous_fingerprint = normalized_fingerprint;
            self.streak = 1;
        }

        self.streak > self.max_identical_failure_streak
    }
}

/// Removes build progress and measured durations while retaining diagnostics,
/// test identities, source locations and assertion values.
fn failure_fingerprint(diagnostic: &str) -> String {
    let fingerprint = diagnostic
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            ![
                "Compiling ",
                "Checking ",
                "Finished ",
                "Blocking waiting for file lock",
                "Nextest run ID ",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix))
        })
        .map(|line| {
            let runner_line = line.trim_start();
            let (status, rest) = runner_line
                .split_once(char::is_whitespace)
                .unwrap_or((runner_line, ""));
            if !matches!(
                status,
                "FAIL" | "PASS" | "TIMEOUT" | "ABORT" | "EXECFAIL" | "LEAK"
            ) {
                return line.to_string();
            }
            let Some((_, details)) = rest
                .trim_start()
                .strip_prefix('[')
                .and_then(|rest| rest.split_once(']'))
                .filter(|(duration, _)| {
                    duration
                        .trim()
                        .strip_suffix('s')
                        .is_some_and(|number| number.trim().parse::<f64>().is_ok())
                })
            else {
                return line.to_string();
            };
            let details = details
                .split_ascii_whitespace()
                .map(|word| {
                    if word
                        .strip_prefix("pid=")
                        .is_some_and(|pid| pid.parse::<u64>().is_ok())
                    {
                        "pid=<dynamic>"
                    } else {
                        word
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");

            format!("{status} [duration] {details}")
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");

    if fingerprint.trim().is_empty() {
        String::new()
    } else {
        fingerprint.to_ascii_lowercase()
    }
}

/// Renders newline-separated details as `- item` lines for output display.
pub(super) fn format_detail_lines(detail: &str) -> String {
    detail
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| format!("- {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Appends a normalized assist-attempt header to the session output buffer.
pub(super) async fn append_assist_header(
    context: &AssistContext,
    notice: TranscriptNotice,
    assist_attempt: usize,
    max_assist_attempts: usize,
    assist_action: &str,
    detail: &str,
) {
    let assist_header = notice.format(format!(
        "Attempt {assist_attempt}/{max_assist_attempts}. {assist_action}\n{detail}"
    ));
    SessionTaskService::append_workflow_notice(
        &context.transcript,
        &context.db,
        &context.app_event_tx,
        &context.session_update_versions,
        &context.id,
        &assist_header,
    )
    .await;
}

/// Executes one assistance run using the current session context and records
/// its usage under `purpose`.
///
/// # Errors
/// Returns an error when the one-shot assist command fails or returns invalid
/// protocol output.
pub(super) async fn run_agent_assist(
    context: &AssistContext,
    prompt: &str,
    purpose: UsagePurpose,
) -> Result<(), SessionError> {
    let input = RunAgentAssistTaskInput {
        app_event_tx: context.app_event_tx.clone(),
        child_pid: Arc::clone(&context.child_pid),
        db: context.db.clone(),
        folder: context.folder.clone(),
        id: context.id.clone(),
        run_client: Arc::clone(&context.run_client),
        prompt: prompt.to_string(),
        purpose,
        session_agent: context.session_agent,
        session_update_versions: context.session_update_versions.clone(),
        transcript: Arc::clone(&context.transcript),
    };
    // A graph node's run leaves the session transcript alone: its attempts
    // are the node's own.
    if context.node_commit.is_some() {
        return SessionTaskService::run_quiet_agent_assist_task(input).await;
    }

    SessionTaskService::run_agent_assist_task(input).await
}

#[cfg(test)]
#[path = "assist_test.rs"]
mod tests;
