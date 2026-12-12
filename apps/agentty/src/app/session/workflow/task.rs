//! Session task execution helpers for process running, output capture, and
//! status persistence.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use ag_contracts::UsagePurpose;
use ag_forge as forge;
use ag_git::{self as git, GitClient};
use ag_telemetry::{Outcome, Span};
use ag_worker::RunClient;
use askama::Template;
use tokio::sync::mpsc;
use tracing::warn;

use super::activity::TurnActivity;
use crate::app::assist::{
    AssistContext, AssistPolicy, FailureTracker, append_assist_header, format_detail_lines,
    run_agent_assist,
};
use crate::app::graph_activity::{GraphActivityRegistry, StatusChange};
use crate::app::node_commit::{HOOK_ENVIRONMENT_PROBLEM, NodeCommitSteps, commit_failure_summary};
use crate::app::service::{AppServices, SessionUpdateVersionMap};
use crate::app::session::{Clock, SessionError, unix_timestamp_from_system_time};
use crate::app::{AppEvent, SessionManager, setting};
use crate::domain::agent::{AgentKind, AgentModel, AgentSelection, ReasoningLevel};
use crate::domain::session::{
    COMMITTING_PROGRESS_LABEL, SessionDiffStats, SessionHandles, SessionId, Status,
};
use crate::domain::session_message::{SessionMessageKind, SessionTranscript};
use crate::domain::setting::SettingName;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::infra::db::{AppRepositories, DbError};
use crate::infra::fs::FsClient;

const AUTO_COMMIT_ASSIST_POLICY: AssistPolicy = AssistPolicy {
    max_attempts: 10,
    max_identical_failure_streak: 3,
};

const COMMIT_MESSAGE_MAX_PROVIDER_CALLS: usize = 8;

pub(super) const SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER: &str =
    "Co-Authored-By: [Agentty](https://github.com/agentty-xyz/agentty)";

const AUTO_COMMIT_ERROR_TRUNCATION_LIMIT: usize = 20_000;

const AUTO_COMMIT_ERROR_TRUNCATED_SECTION_MARKER: &str =
    "[Commit error was truncated to fit context window]";

/// Askama view model for rendering auto-commit recovery prompts.
#[derive(Template)]
#[template(path = "auto_commit_assist_prompt.md", escape = "none")]
struct AutoCommitAssistPromptTemplate<'a> {
    commit_error: &'a str,
}

/// Askama view model for rendering session commit-message generation prompts.
#[derive(Template)]
#[template(path = "session_commit_message_prompt.md", escape = "none")]
struct SessionCommitMessagePromptTemplate<'a> {
    /// Existing commit message continuity after removing Agentty's trailer.
    current_commit_message: &'a str,
    /// Whether the payload contains filenames and conversation instead of a
    /// diff.
    fallback: bool,
    /// Diff or fallback context wrapped in a fence sized for its content.
    fenced_diff: &'a str,
    /// Whether the message is for one follow-up commit on a published branch
    /// instead of the whole session.
    follow_up: bool,
    /// Bounded user requests that guide scope and message formatting, never
    /// proof of completion.
    user_requests: &'a str,
}

/// Askama view model for semantic review-request metadata reconciliation.
#[derive(Template)]
#[template(path = "review_request_metadata_prompt.md", escape = "none")]
struct ReviewRequestMetadataPromptTemplate<'a> {
    /// Serialized current remote metadata treated as untrusted input.
    current_metadata: &'a str,
    /// Serialized generated metadata from the cumulative session commit.
    generated_metadata: &'a str,
}

/// Bound context for applying status transitions to one live session.
pub(crate) struct StatusTransition {
    /// App event sender used for session-update notifications.
    app_event_tx: mpsc::UnboundedSender<AppEvent>,
    /// Clock used for persisted status timing.
    clock: Arc<dyn Clock>,
    /// Repository bundle used for status persistence.
    db: AppRepositories,
    /// Graph leases that may defer a turn's `Review`, when the caller starts
    /// or ends turns.
    graph_activity: Option<GraphActivityRegistry>,
    /// Stable session identifier receiving the transition.
    session_id: SessionId,
    /// Per-app session update versions shared with the main runtime.
    session_update_versions: SessionUpdateVersionMap,
    /// Shared in-memory status handle synchronized with persistence.
    status: Arc<Mutex<Status>>,
}

impl StatusTransition {
    /// Creates a transition context from shared services and runtime handles.
    pub(crate) fn from_services(
        services: &AppServices,
        handles: &SessionHandles,
        session_id: impl Into<SessionId>,
    ) -> Self {
        Self {
            app_event_tx: services.event_sender(),
            clock: services.clock(),
            db: services.db().clone(),
            graph_activity: Some(services.graph_activity.clone()),
            session_id: session_id.into(),
            session_update_versions: services.session_update_versions(),
            status: Arc::clone(&handles.status),
        }
    }

    /// Creates a transition context from already-decomposed workflow inputs.
    pub(crate) fn from_parts(
        app_event_tx: mpsc::UnboundedSender<AppEvent>,
        clock: Arc<dyn Clock>,
        db: AppRepositories,
        session_id: impl Into<SessionId>,
        session_update_versions: SessionUpdateVersionMap,
        status: Arc<Mutex<Status>>,
    ) -> Self {
        Self {
            app_event_tx,
            clock,
            db,
            graph_activity: None,
            session_id: session_id.into(),
            session_update_versions,
            status,
        }
    }

    /// Lets held graph leases defer this caller's turn-ending `Review`.
    pub(crate) fn with_graph_activity(mut self, graph_activity: GraphActivityRegistry) -> Self {
        self.graph_activity = Some(graph_activity);

        self
    }

    /// Applies a status transition using the bound session dependencies.
    ///
    /// A `Review` deferred to a held graph lease counts as applied.
    pub(crate) async fn apply(&self, status: Status) -> bool {
        let change = match &self.graph_activity {
            Some(graph_activity) => {
                graph_activity.transition(&self.session_id, &self.status, status)
            }
            None => StatusChange::set(
                &mut self.status.lock().unwrap_or_else(PoisonError::into_inner),
                status,
            ),
        };
        match change {
            StatusChange::Applied | StatusChange::Held => {}
            StatusChange::Deferred => return true,
            StatusChange::Rejected => return false,
        }
        let _publication = match &self.graph_activity {
            Some(graph_activity) => Some(graph_activity.lock_publication().await),
            None => None,
        };
        // A lease on another task may have changed the status since; persist
        // the latest value so this write never overwrites a newer one.
        let published = *self.status.lock().unwrap_or_else(PoisonError::into_inner);
        SessionTaskService::publish_status(
            self.clock.as_ref(),
            &self.db,
            &self.app_event_tx,
            &self.session_update_versions,
            self.session_id.as_str(),
            published,
        )
        .await;

        true
    }

    /// Applies a status transition or returns a workflow error for invalid
    /// state-machine edges.
    pub(crate) async fn apply_or_invalid_transition(
        &self,
        status: Status,
    ) -> Result<(), SessionError> {
        if self.apply(status).await {
            return Ok(());
        }

        Err(SessionError::Workflow(format!(
            "Invalid status transition to {status}"
        )))
    }
}

/// How auto-commit records pending changes on the session branch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SessionCommitMode<'a> {
    /// Creates or amends the single commit that holds every change since
    /// `base_branch`, used while the branch is unpublished.
    Evolving {
        /// Branch the session branch forked from.
        base_branch: &'a str,
    },
    /// Adds one commit holding only the pending changes, used once the branch
    /// is published so remote history grows instead of being rewritten.
    FollowUp,
    /// Creates or amends the single commit of a graph node's task worktree,
    /// as [`Self::Evolving`] does, with a message cleaned of mentions and
    /// issue references, since the branch is later published as the node's
    /// pull request.
    Node {
        /// Commit the task worktree's branch started from.
        base_commit: &'a str,
        /// The task worktree's id, which a message cleaned to nothing names.
        worktree_id: &'a str,
        /// Who the commit is written and committed by, whatever Git's
        /// configuration names; `None` leaves it to that configuration.
        identity: Option<&'a git::CommitIdentity>,
    },
}

impl<'a> SessionCommitMode<'a> {
    /// Returns the ref that commit evidence is diffed against: the fork point
    /// for the evolving commit, or `HEAD` for a follow-up commit, which holds
    /// only the changes pending on top of it.
    fn evidence_base(self) -> &'a str {
        match self {
            Self::Evolving { base_branch }
            | Self::Node {
                base_commit: base_branch,
                ..
            } => base_branch,
            Self::FollowUp => "HEAD",
        }
    }

    /// Returns whether pending changes go into a new commit.
    fn is_follow_up(self) -> bool {
        self == Self::FollowUp
    }

    /// Returns the task worktree whose node commit this is, if it is one.
    fn node_worktree(self) -> Option<&'a str> {
        match self {
            Self::Node { worktree_id, .. } => Some(worktree_id),
            Self::Evolving { .. } | Self::FollowUp => None,
        }
    }

    /// Commits all pending changes with `commit_message`, amending the
    /// evolving session commit or adding a follow-up commit, after `hooks`
    /// runs the repository's `pre-commit` hook.
    fn commit(
        self,
        git_client: &dyn GitClient,
        folder: std::path::PathBuf,
        commit_message: String,
        hooks: Arc<dyn git::CommitHookRunner>,
    ) -> git::GitFuture<Result<(), git::GitError>> {
        match self {
            Self::Node {
                base_commit,
                identity: Some(identity),
                ..
            } => git_client.commit_node_changes(
                folder,
                base_commit.to_string(),
                commit_message,
                identity.clone(),
                hooks,
            ),
            Self::Evolving { base_branch }
            | Self::Node {
                base_commit: base_branch,
                identity: None,
                ..
            } => git_client.commit_all_preserving_single_commit(
                folder,
                base_branch.to_string(),
                commit_message,
                git::SingleCommitMessageStrategy::Replace,
                hooks,
            ),
            Self::FollowUp => git_client.commit_all(folder, commit_message, hooks),
        }
    }
}

/// The branch an automatic commit records pending changes on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AutoCommitBase<'a> {
    /// The session branch, as [`SessionTaskService::session_commit_mode`]
    /// selects; a new session-wide message also retitles the session.
    Session,
    /// A task worktree's own branch, as one evolving commit against its
    /// base commit.
    TaskWorktree(TaskWorktreeCommit<'a>),
}

/// A graph node's commit on its task worktree's own branch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TaskWorktreeCommit<'a> {
    /// Commit the task worktree's branch started from, its fork point.
    pub(crate) base_commit: &'a str,
    /// The task worktree's branch, which the commit notice names.
    pub(crate) branch: &'a str,
    /// Graph node whose work the commit holds, which the notice names.
    pub(crate) node_id: &'a str,
    /// The task worktree's id, which a message cleaned to nothing names.
    pub(crate) worktree_id: &'a str,
}

/// Generated session commit details for one successful auto-commit run.
pub(crate) struct SessionCommitOutcome {
    /// Short hash of the rewritten or created `HEAD` commit.
    pub(crate) commit_hash: String,
    /// Commit title/body stored on the session branch `HEAD`: the cumulative
    /// session message, or one turn's message for a follow-up commit.
    pub(crate) commit_message: String,
    /// Whether the commit was added on top of a published branch and so
    /// describes one turn instead of the whole session.
    pub(crate) is_follow_up: bool,
}

/// Evidence shape rendered into one commit-message prompt.
#[derive(Clone, Copy)]
struct CommitPromptEvidence {
    /// Whether the payload contains filenames and conversation instead of a
    /// diff.
    fallback: bool,
    /// Whether the evidence covers only the pending changes of one follow-up
    /// commit instead of the whole session.
    follow_up: bool,
}

/// Terminal result of the automatic session-commit phase.
///
/// Callers must distinguish a clean worktree from a failed commit so a push of
/// the previous `HEAD` cannot be mistaken for delivery of the agent's latest
/// changes.
pub(crate) enum AutoCommitOutcome {
    /// Pending worktree changes were committed successfully.
    Committed(SessionCommitOutcome),
    /// The worktree contained no changes to commit.
    NoChanges,
    /// Agentty could not commit the pending worktree changes.
    Failed {
        /// The failed `pre-commit` hook and the first line of its output,
        /// or else the first line of the failure, cleaned as an excerpt.
        summary: String,
    },
}

/// Inputs needed to execute an agent-assisted edit task.
pub(crate) struct RunAgentAssistTaskInput {
    /// App event sender used for progress and status updates.
    pub(crate) app_event_tx: mpsc::UnboundedSender<AppEvent>,
    /// Session PID slot for CLI cancellation or retained app-server accounting.
    pub(crate) child_pid: Arc<Mutex<Option<u32>>>,
    /// Repository bundle used for transcript and status persistence.
    pub(crate) db: AppRepositories,
    /// Session worktree folder where the assist prompt runs.
    pub(crate) folder: std::path::PathBuf,
    /// Session identifier for persisted updates.
    pub(crate) id: String,
    /// Provider-neutral boundary for the isolated assist prompt.
    pub(crate) run_client: Arc<dyn RunClient>,
    /// One-shot assist prompt submitted to the agent.
    pub(crate) prompt: String,
    /// Work the assist prompt's usage is recorded under.
    pub(crate) purpose: UsagePurpose,
    /// Session agent/model selection used for agent metadata and parsing.
    pub(crate) session_agent: AgentSelection,
    /// Per-app session update versions shared with the main runtime.
    pub(crate) session_update_versions: SessionUpdateVersionMap,
    /// Shared typed transcript snapshot mirrored to the render layer.
    pub(crate) transcript: Arc<Mutex<SessionTranscript>>,
}

/// Typed payload for appending one raw conversation message to the transcript
/// and durable message table.
pub(crate) struct SessionTranscriptMessageAppend<'a> {
    /// Raw conversation message kind persisted in `session_message`.
    pub(crate) kind: SessionMessageKind,
    /// Raw user or assistant content persisted without TUI formatting.
    pub(crate) raw_content: &'a str,
}

/// Stateless helpers for session process execution and output handling.
pub(crate) struct SessionTaskService;

impl SessionTaskService {
    /// Increments and returns the latest observable-state version for one
    /// session handle bundle within the current app runtime.
    pub(crate) fn next_session_update_version(
        session_update_versions: &SessionUpdateVersionMap,
        id: &str,
    ) -> u64 {
        let mut session_update_versions = session_update_versions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = session_update_versions
            .entry(SessionId::from(id))
            .or_insert(0);
        *entry += 1;

        *entry
    }

    /// Removes the cached observable-state version for one deleted session so
    /// the current app runtime does not accumulate stale version entries.
    pub(crate) fn remove_session_update_version(
        session_update_versions: &SessionUpdateVersionMap,
        id: &str,
    ) {
        let mut session_update_versions = session_update_versions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        session_update_versions.remove(id);
    }

    /// Bumps one session's observable-state version and emits a matching
    /// [`AppEvent::SessionUpdated`] event for targeted snapshot sync.
    ///
    /// Returns the emitted version so callers and tests can observe the exact
    /// version recorded in the shared update map.
    pub(crate) fn emit_session_updated(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        session_update_versions: &SessionUpdateVersionMap,
        id: &str,
    ) -> u64 {
        let version = Self::next_session_update_version(session_update_versions, id);
        Self::send_app_event(
            app_event_tx,
            AppEvent::SessionUpdated {
                session_id: SessionId::from(id),
                version,
            },
            Some(id),
            "SessionUpdated",
        );

        version
    }

    /// Recomputes and persists diff-derived metadata using the session
    /// worktree diff.
    ///
    /// Unknown refreshes persist only unknown availability, preserving the
    /// last known size and line totals. Returns the refresh result when the
    /// base-branch lookup and persistence both succeed.
    pub(crate) async fn refresh_persisted_session_diff_stats(
        db: &AppRepositories,
        fs_client: &dyn FsClient,
        git_client: &dyn GitClient,
        session_id: &str,
        folder: &Path,
    ) -> Option<SessionDiffStats> {
        let base_branch = match db.sessions().get_session_base_branch(session_id).await {
            Ok(base_branch) => base_branch?,
            Err(error) => {
                warn!(
                    session_id = session_id,
                    error = %error,
                    "failed to load session base branch while refreshing diff stats"
                );

                return None;
            }
        };

        let diff_stats = SessionManager::session_diff_stats_for_folder(
            fs_client,
            git_client,
            folder,
            &base_branch,
        )
        .await;
        let persist_result = match diff_stats {
            SessionDiffStats::Known {
                added_lines,
                deleted_lines,
                has_diff,
                session_size,
            } => {
                db.sessions()
                    .update_session_diff_stats(
                        added_lines,
                        deleted_lines,
                        has_diff,
                        session_id,
                        &session_size.to_string(),
                    )
                    .await
            }
            SessionDiffStats::Unknown => db.sessions().mark_session_diff_unknown(session_id).await,
        };
        if let Err(error) = persist_result {
            warn!(
                session_id = session_id,
                error = %error,
                "failed to persist refreshed session diff stats"
            );

            return None;
        }

        Some(diff_stats)
    }

    /// Commits pending worktree changes and reports user-visible outcomes.
    ///
    /// Successful commit hashes and no-op commit notices are emitted as
    /// transient workflow notices so the transcript stays focused on agent
    /// output. Commit errors remain persisted in session output for diagnostic
    /// history. Commit-message generation and any auto-commit recovery prompt
    /// use the resolved auto-commit model for the session. Successful commits
    /// also request an immediate git-status refresh so footer ahead/behind
    /// counts do not wait for the background poller. The active loader shows a
    /// dedicated committing label for the full auto-commit phase.
    ///
    /// A task worktree's commit, which `base` names, runs beside the
    /// session's own work, so it neither shows the committing label nor
    /// retitles the session.
    ///
    /// A graph node's commit, which the context's `node_commit` names, keeps
    /// its steps and attempts on the node instead of the session: they
    /// never reach the status line or the transcript, and the chat gets one
    /// outcome line when the commit settles. A failure's line names the
    /// failed hook and the first line of its error.
    pub(in crate::app) async fn handle_auto_commit(
        context: AssistContext,
        base: AutoCommitBase<'_>,
    ) -> AutoCommitOutcome {
        let is_session = base == AutoCommitBase::Session;
        let shows_progress = is_session && context.node_commit.is_none();
        if shows_progress {
            Self::set_session_progress(
                &context.app_event_tx,
                &context.id,
                Some(COMMITTING_PROGRESS_LABEL.to_string()),
            );
        }
        // The commit's entry leaves the registry however this ends, a dropped
        // future or a panic included.
        let _settled = context.node_commit.as_ref().map(|steps| {
            steps.committing();
            steps.settle_on_drop()
        });

        let outcome = match Self::commit_changes_with_assist(&context, base).await {
            Ok(Some(outcome)) => {
                Self::append_pre_commit_hook_warning(&context).await;
                // A follow-up commit describes one turn, so the title keeps
                // the session-wide wording it had when the branch was
                // published.
                if is_session && !outcome.is_follow_up {
                    SessionManager::update_session_title_from_commit_message(
                        &context.db,
                        &context.id,
                        &outcome.commit_message,
                        &context.app_event_tx,
                    )
                    .await;
                }

                let place = match (base, &context.node_commit) {
                    (AutoCommitBase::TaskWorktree(commit), _) => {
                        format!("node `{}` on `{}` ", commit.node_id, commit.branch)
                    }
                    (AutoCommitBase::Session, Some(steps)) => {
                        format!("node `{}` ", steps.node_id())
                    }
                    (AutoCommitBase::Session, None) => String::new(),
                };
                let message = TranscriptNotice::Commit.format_line(format!(
                    "committed {place}with hash `{}`",
                    outcome.commit_hash
                ));
                Self::emit_session_workflow_notice(&context.app_event_tx, &context.id, message);
                Self::request_git_status_refresh(&context.app_event_tx);

                AutoCommitOutcome::Committed(outcome)
            }
            Ok(None) => {
                let place = context
                    .node_commit
                    .as_ref()
                    .map_or_else(String::new, |steps| {
                        format!(" for node `{}`", steps.node_id())
                    });
                let message =
                    TranscriptNotice::Commit.format_line(format!("No changes to commit{place}."));
                Self::emit_session_workflow_notice(&context.app_event_tx, &context.id, message);

                AutoCommitOutcome::NoChanges
            }
            Err(commit_error) => {
                let summary = commit_failure_summary(&commit_error.to_string());
                if let Some(steps) = &context.node_commit {
                    // The node's own transcript is a throwaway, so its
                    // failure goes to the session chat.
                    steps.report_failure(&summary).await;
                } else {
                    let message = TranscriptNotice::CommitError.format(&commit_error);
                    Self::append_workflow_notice(
                        &context.transcript,
                        &context.db,
                        &context.app_event_tx,
                        &context.session_update_versions,
                        &context.id,
                        &message,
                    )
                    .await;
                }

                AutoCommitOutcome::Failed { summary }
            }
        };

        if shows_progress {
            Self::clear_session_progress(&context.app_event_tx, &context.id);
        }

        outcome
    }

    /// Appends one advisory per distinct missing-hook warning when a
    /// successful commit ran without the configured pre-commit hook.
    async fn append_pre_commit_hook_warning(context: &AssistContext) {
        match context
            .git_client
            .check_pre_commit_hook_ready(context.folder.clone())
            .await
        {
            Ok(()) => {}
            Err(error @ git::GitError::PreCommitHookMissing { .. }) => {
                let message = TranscriptNotice::CommitWarning.format(error);
                // The node's own transcript is a throwaway, so the warning
                // is recorded once in the session chat that stores it.
                let transcript = context
                    .node_commit
                    .as_ref()
                    .map_or(&context.transcript, NodeCommitSteps::chat);
                let warning_already_recorded = transcript
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .messages()
                    .iter()
                    .any(|transcript_message| {
                        transcript_message.kind == SessionMessageKind::WorkflowNotice
                            && transcript_message.content == message
                    });
                if warning_already_recorded {
                    return;
                }

                Self::append_workflow_notice(
                    transcript,
                    &context.db,
                    &context.app_event_tx,
                    &context.session_update_versions,
                    &context.id,
                    &message,
                )
                .await;
            }
            Err(error) => {
                warn!(
                    session_id = context.id,
                    error = %error,
                    "failed to inspect pre-commit hook readiness after session commit"
                );
            }
        }
    }

    /// Requests one immediate reducer-driven git-status refresh.
    pub(super) fn request_git_status_refresh(app_event_tx: &mpsc::UnboundedSender<AppEvent>) {
        Self::send_app_event(
            app_event_tx,
            AppEvent::RefreshGitStatus,
            None,
            "RefreshGitStatus",
        );
    }

    /// Emits one transient workflow notice for the session output panel.
    pub(super) fn emit_session_workflow_notice(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        id: &str,
        message: String,
    ) {
        Self::send_app_event(
            app_event_tx,
            AppEvent::SessionWorkflowNoticeUpdated {
                notice: message,
                session_id: SessionId::from(id),
            },
            Some(id),
            "SessionWorkflowNoticeUpdated",
        );
    }

    /// Loads the project-scoped toggle that controls whether generated session
    /// commit messages include the Agentty coauthor trailer.
    ///
    /// New projects default this toggle to disabled until a valid persisted
    /// boolean overrides it.
    pub(crate) async fn load_include_coauthored_by_agentty_setting(
        db: &AppRepositories,
        session_id: &str,
    ) -> bool {
        Self::load_disabled_project_toggle(db, session_id, SettingName::IncludeCoauthoredByAgentty)
            .await
    }

    /// Loads the project-scoped toggle that lets the session's sandboxed
    /// commands use the host's dependency caches instead of per-session
    /// copies.
    ///
    /// It stays disabled until a valid persisted boolean enables it, so a
    /// failed or invalid read never weakens the sandbox.
    pub(crate) async fn load_host_cache_sharing(
        db: &AppRepositories,
        session_id: &str,
    ) -> ag_contracts::HostCacheSharing {
        ag_contracts::HostCacheSharing::from_enabled(
            Self::load_disabled_project_toggle(db, session_id, SettingName::ShareHostCaches).await,
        )
    }

    /// Loads the boolean `setting` of the session's project, `false` unless
    /// a valid persisted value says otherwise.
    async fn load_disabled_project_toggle(
        db: &AppRepositories,
        session_id: &str,
        setting: SettingName,
    ) -> bool {
        let project_id = match db.sessions().load_session_project_id(session_id).await {
            Ok(project_id) => project_id,
            Err(error) => {
                warn!(
                    session_id = session_id,
                    setting = %setting,
                    error = %error,
                    "failed to load session project while reading a project toggle"
                );

                return false;
            }
        };
        let Some(project_id) = project_id else {
            return false;
        };

        let persisted_value = match db.settings().get_project_setting(project_id, setting).await {
            Ok(persisted_value) => persisted_value,
            Err(error) => {
                warn!(
                    project_id,
                    setting = %setting,
                    error = %error,
                    "failed to load a project toggle"
                );

                return false;
            }
        };
        let Some(setting_value) = persisted_value else {
            return false;
        };

        match setting_value.parse::<bool>() {
            Ok(parsed_value) => parsed_value,
            Err(error) => {
                warn!(
                    project_id,
                    setting = %setting,
                    value = setting_value,
                    error = %error,
                    "failed to parse a persisted project toggle"
                );

                false
            }
        }
    }

    /// Appends the notice that focused-review suggestions are addressed
    /// automatically, directly after a session's first prompt.
    ///
    /// Stays silent when the session's project disables automatic addressing,
    /// because no remediation turn would run.
    pub(crate) async fn append_auto_address_notice(
        transcript: &Arc<Mutex<SessionTranscript>>,
        db: &AppRepositories,
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        session_update_versions: &SessionUpdateVersionMap,
        session_id: &str,
    ) {
        let Ok(Some(project_id)) = db.sessions().load_session_project_id(session_id).await else {
            return;
        };
        let is_enabled = setting::load_project_bool_setting_from_repositories(
            db,
            project_id,
            SettingName::AutoAddressReviewComments,
            true,
        )
        .await;
        if !is_enabled {
            return;
        }

        let notice = TranscriptNotice::AutoAddress.format(format!(
            "Agentty applies focused-review suggestions automatically, up to {} times per \
             message. Turn off Auto Address Comments in Settings to disable this for the project.",
            crate::app::prompt_intent::MAX_AUTO_ADDRESS_REVIEW_ITERATIONS
        ));
        Self::append_workflow_notice(
            transcript,
            db,
            app_event_tx,
            session_update_versions,
            session_id,
            &notice,
        )
        .await;
    }

    /// Loads the agent/model selection used by auto-commit utility prompts for
    /// one session.
    ///
    /// This prefers the active project's `DefaultFastAgent` and
    /// `DefaultFastModel`, falls back through the smart defaults, and finally
    /// returns `fallback_selection` when no persisted setting can be parsed.
    /// Persisted defaults apply only when they resolve to one of
    /// `available_agent_kinds`, so Harness-only setups never fall back to a
    /// missing CLI, or, for a Fast default naming a Harness model, while
    /// `ready_harness_models` lists it.
    pub(crate) async fn load_auto_commit_agent_setting(
        db: &AppRepositories,
        session_id: &str,
        fallback_selection: AgentSelection,
        available_agent_kinds: &[AgentKind],
        ready_harness_models: &[AgentModel],
    ) -> AgentSelection {
        let project_id = match db.sessions().load_session_project_id(session_id).await {
            Ok(project_id) => project_id,
            Err(error) => {
                warn!(
                    session_id = session_id,
                    error = %error,
                    "failed to load session project while resolving auto-commit model"
                );

                return fallback_selection;
            }
        };

        setting::load_session_utility_agent_selection_from_repositories(
            db,
            project_id,
            fallback_selection,
            available_agent_kinds,
            ready_harness_models,
        )
        .await
    }

    /// Loads the fast-role reasoning effort used by auto-commit utility
    /// prompts for one session.
    pub(crate) async fn load_auto_commit_reasoning_level(
        db: &AppRepositories,
        session_id: &str,
    ) -> ReasoningLevel {
        let Some(project_id) = db
            .sessions()
            .load_session_project_id(session_id)
            .await
            .ok()
            .flatten()
        else {
            return ReasoningLevel::default();
        };

        db.settings()
            .load_project_reasoning_level(project_id, SettingName::DefaultFastReasoningLevel)
            .await
            .unwrap_or_default()
    }

    /// Loads the Fast-role response speed used by auto-commit utility prompts
    /// for one session.
    pub(crate) async fn load_auto_commit_speed_mode(
        db: &AppRepositories,
        session_id: &str,
    ) -> crate::domain::agent::SpeedMode {
        let project_id = db
            .sessions()
            .load_session_project_id(session_id)
            .await
            .ok()
            .flatten();

        setting::load_project_speed_mode_setting(db, project_id, SettingName::DefaultFastSpeedMode)
            .await
    }

    /// Reconciles current remote review-request metadata with the latest
    /// cumulative session state while retaining intentional user additions.
    ///
    /// Without `current_metadata`, no review request exists yet: the
    /// generated title is the baseline, which repository PR/MR title rules
    /// may rewrite.
    pub(crate) async fn review_request_metadata(
        current_metadata: Option<&forge::ReviewRequestMetadata>,
        folder: &Path,
        generated_description: &str,
        generated_title: &str,
        run_client: &dyn RunClient,
        session_agent: AgentSelection,
    ) -> Result<forge::ReviewRequestMetadata, SessionError> {
        let current_metadata =
            current_metadata.map(|current_metadata| forge::ReviewRequestMetadata {
                body: crate::app::review_request::strip_attribution(&current_metadata.body),
                title: current_metadata.title.clone(),
            });
        let prompt = Self::review_request_metadata_prompt(
            current_metadata.as_ref(),
            generated_description,
            generated_title,
        );
        let current_metadata = current_metadata.unwrap_or_else(|| forge::ReviewRequestMetadata {
            body: String::new(),
            title: generated_title.to_string(),
        });
        let submission = ag_worker::in_scope(
            ag_worker::RunScope {
                usage_purpose: Some(UsagePurpose::PullRequest),
                ..ag_worker::RunScope::default()
            },
            run_client.submit(ag_contracts::OneShotRequest {
                activity_tx: None,
                attachments: Vec::new(),
                execution_policy: ag_contracts::ExecutionPolicy::default(),
                provider_call_budget: Some(ag_contracts::ProviderCallBudget::new(8)),
                harness: (session_agent.kind()).to_string(),
                child_pid: None,
                folder: folder.to_path_buf(),
                model: (session_agent.model()).as_str().to_string(),
                permission_mode: ag_contracts::PermissionMode::ReadOnly,
                prompt,
                request_kind: ag_contracts::AgentRequestKind::ReviewMetadata,
                session_turn_kind: ag_protocol::SessionTurnKind::Chat,
                reasoning_level: crate::domain::agent::ReasoningLevel::default(),
                speed_mode: crate::domain::agent::SpeedMode::Normal,
            }),
        )
        .await?;
        let answer_text = submission.response.to_answer_display_text();
        let evaluation = serde_json::from_str::<ag_protocol::ReviewMetadata>(answer_text.trim())
            .map_err(|error| {
                SessionError::Workflow(format!(
                    "Failed to parse review-request metadata evaluation: {error}"
                ))
            })?;
        let title = if evaluation.is_title_change_significant {
            let title = evaluation.title.trim();
            if title.is_empty() || title.lines().count() != 1 {
                return Err(SessionError::Workflow(
                    "Review-request metadata evaluation returned an invalid title".to_string(),
                ));
            }

            title.to_string()
        } else {
            current_metadata.title.clone()
        };
        let description =
            crate::app::review_request::normalize_attribution(&evaluation.description, false)?;
        if description.trim().is_empty() {
            return Err(SessionError::Workflow(
                "Review-request metadata evaluation returned an empty description".to_string(),
            ));
        }
        Self::validate_preserved_review_content(&current_metadata.body, &description)?;
        Ok(forge::ReviewRequestMetadata {
            body: description,
            title,
        })
    }

    async fn commit_changes_with_assist(
        context: &AssistContext,
        base: AutoCommitBase<'_>,
    ) -> Result<Option<SessionCommitOutcome>, SessionError> {
        let mut failure_tracker =
            FailureTracker::new(AUTO_COMMIT_ASSIST_POLICY.max_identical_failure_streak);
        // Every failed attempt past `max_attempts` returns its commit error,
        // so this loop always ends through one of the match arms below.
        let mut assist_attempt = 0;
        loop {
            assist_attempt += 1;
            if assist_attempt > 1
                && let Some(steps) = &context.node_commit
            {
                steps.committing();
            }
            match Self::commit_changes_with_git_client(context, base).await {
                Ok(commit_outcome) => {
                    return Ok(Some(commit_outcome));
                }
                Err(commit_error) if commit_error.to_string().contains("Nothing to commit") => {
                    return Ok(None);
                }
                Err(SessionError::Git(error)) if error.is_index_locked() => {
                    return Err(SessionError::Workflow(format!(
                        "Auto-commit blocked by a Git index lock after retries. Wait for any \
                         active Git operation to finish, then retry. If the lock persists, have \
                         the repository owner confirm it is stale before removing it. \
                         Linked-worktree locks may be outside the session workspace. Agentty left \
                         the lock and your changes intact; commit assistance cannot repair this \
                         failure.\n\n{error}"
                    )));
                }
                Err(SessionError::Git(error)) if error.is_pre_commit_tool_missing() => {
                    // Edits to the files cannot give the hook its tool, so no
                    // assistance attempt is spent on it.
                    return Err(SessionError::Workflow(format!(
                        "Auto-commit blocked: {HOOK_ENVIRONMENT_PROBLEM}. Install the tool the \
                         hook runs, or put it on the `PATH` of the commit environment, then \
                         retry. Agentty left your changes intact; commit assistance cannot repair \
                         this failure.\n\n{error}"
                    )));
                }
                Err(commit_error) if is_input_size_error(&commit_error) => {
                    return Err(commit_error);
                }
                Err(commit_error) => {
                    let commit_error_str = commit_error.to_string();
                    if failure_tracker.observe(&commit_error_str) {
                        return Err(SessionError::Workflow(format!(
                            "Auto-commit assistance made no progress: repeated identical commit \
                             failure. Last error: {commit_error_str}"
                        )));
                    }

                    if assist_attempt > AUTO_COMMIT_ASSIST_POLICY.max_attempts {
                        return Err(commit_error);
                    }

                    match &context.node_commit {
                        Some(steps) => steps.attempt_failed(
                            (assist_attempt, AUTO_COMMIT_ASSIST_POLICY.max_attempts),
                            &commit_error_str,
                        ),
                        None => {
                            Self::append_commit_assist_header(
                                context,
                                assist_attempt,
                                &commit_error_str,
                            )
                            .await;
                        }
                    }
                    Self::run_commit_assist_for_error(context, &commit_error_str).await?;
                }
            }
        }
    }

    /// Commits all worktree changes and returns the current `HEAD` short hash.
    ///
    /// The model used for commit-message generation is resolved from the
    /// session's auto-commit settings before the git commit is attempted. A
    /// task worktree's changes always go into one evolving commit against
    /// its base commit, since its branch is never published.
    ///
    /// # Errors
    /// Returns an error if commit-message generation, staging/commit, or
    /// `HEAD` resolution fails.
    async fn commit_changes_with_git_client(
        context: &AssistContext,
        base: AutoCommitBase<'_>,
    ) -> Result<SessionCommitOutcome, SessionError> {
        let base_branch = match base {
            AutoCommitBase::Session => context
                .db
                .sessions()
                .get_session_base_branch(&context.id)
                .await?
                .ok_or_else(|| {
                    SessionError::Workflow(
                        "Missing session base branch for auto-commit".to_string(),
                    )
                })?,
            AutoCommitBase::TaskWorktree(commit) => commit.base_commit.to_string(),
        };
        let auto_commit_agent = Self::load_auto_commit_agent_setting(
            &context.db,
            &context.id,
            context.session_agent,
            &context.available_agent_kinds,
            &context.harness_models.ready_models(),
        )
        .await;
        let auto_commit_reasoning_level =
            Self::load_auto_commit_reasoning_level(&context.db, &context.id).await;
        let auto_commit_speed_mode =
            Self::load_auto_commit_speed_mode(&context.db, &context.id).await;
        let identity = match base {
            AutoCommitBase::Session => None,
            AutoCommitBase::TaskWorktree(_) => Self::node_commit_identity(context).await?,
        };
        let commit_mode = match base {
            AutoCommitBase::Session => {
                Self::session_commit_mode(&context.db, &context.id, &base_branch).await?
            }
            AutoCommitBase::TaskWorktree(commit) => SessionCommitMode::Node {
                base_commit: &base_branch,
                worktree_id: commit.worktree_id,
                identity: identity.as_ref(),
            },
        };

        Self::commit_session_changes(
            (
                context.git_client.as_ref(),
                Arc::clone(&context.commit_hooks),
            ),
            &context.folder,
            commit_mode,
            (
                auto_commit_agent,
                auto_commit_reasoning_level,
                auto_commit_speed_mode,
            ),
            context.run_client.as_ref(),
            Self::load_include_coauthored_by_agentty_setting(&context.db, &context.id).await,
            context.transcript.as_ref(),
        )
        .await
    }

    /// Returns who a node commit of the session is written and committed
    /// by: the identity the user allowed publishing under, or, before they
    /// decide, the one their global Git configuration sets, which is the one
    /// they are then shown. An agent can write the repository's
    /// configuration, so its identity never names who a published commit is
    /// by.
    async fn node_commit_identity(
        context: &AssistContext,
    ) -> Result<Option<git::CommitIdentity>, SessionError> {
        let decided = context
            .db
            .node_pull_requests()
            .load_session_node_publish(&context.id)
            .await?
            .and_then(|decision| decision.identity);
        if let Some(identity) = decided {
            return Ok(Some(git::CommitIdentity {
                name: identity.name,
                email: identity.email,
            }));
        }

        // A global configuration that cannot be read names no one; the
        // publishing check then holds the commit back.
        Ok(context
            .git_client
            .global_commit_identity()
            .await
            .ok()
            .flatten())
    }

    async fn append_commit_assist_header(
        context: &AssistContext,
        assist_attempt: usize,
        commit_error: &str,
    ) {
        let formatted_error = Self::format_commit_error_for_display(commit_error);
        append_assist_header(
            context,
            TranscriptNotice::CommitAssist,
            assist_attempt,
            AUTO_COMMIT_ASSIST_POLICY.max_attempts,
            "Resolving auto-commit failure:",
            &formatted_error,
        )
        .await;
    }

    async fn run_commit_assist_for_error(
        context: &AssistContext,
        commit_error: &str,
    ) -> Result<(), SessionError> {
        let compacted_error = compact_commit_error_for_assist(commit_error);
        let prompt = Self::auto_commit_assist_prompt(&compacted_error);

        run_agent_assist(context, &prompt, UsagePurpose::CommitAssist)
            .await
            .map_err(|error| error.with_context("Commit assistance failed"))
    }

    /// Renders the commit-assistance prompt from the markdown template.
    fn auto_commit_assist_prompt(commit_error: &str) -> String {
        let commit_error = serde_json::json!(commit_error.trim()).to_string();
        let template = AutoCommitAssistPromptTemplate {
            commit_error: &commit_error,
        };

        // This template writes borrowed strings into a `String`, whose
        // formatter cannot fail.
        template.render().unwrap_or_default()
    }

    fn format_commit_error_for_display(commit_error: &str) -> String {
        format_detail_lines(commit_error)
    }

    /// Renders the commit-message generation prompt from the markdown
    /// template.
    fn session_commit_message_prompt(
        diff: &str,
        current_commit_message: Option<&str>,
        user_requests: &str,
        evidence: CommitPromptEvidence,
    ) -> String {
        let stripped_current_commit_message =
            current_commit_message.map_or_else(String::new, strip_agentty_coauthor_trailer);
        let fence = ag_protocol::diff_fence(diff);
        let language = if evidence.fallback { "text" } else { "diff" };
        let fenced_diff = format!("{fence}{language}\n{diff}\n{fence}");
        let template = SessionCommitMessagePromptTemplate {
            current_commit_message: &serde_json::json!(stripped_current_commit_message.trim())
                .to_string(),
            user_requests,
            fallback: evidence.fallback,
            fenced_diff: &fenced_diff,
            follow_up: evidence.follow_up,
        };

        // This template writes borrowed strings and a boolean into a
        // `String`, whose formatter cannot fail.
        template.render().unwrap_or_default()
    }

    /// Renders the semantic review-request metadata reconciliation prompt.
    /// Missing current metadata renders as `null`, which the prompt treats as
    /// initial creation.
    fn review_request_metadata_prompt(
        current_metadata: Option<&forge::ReviewRequestMetadata>,
        generated_description: &str,
        generated_title: &str,
    ) -> String {
        let current_metadata_json = current_metadata
            .map_or(serde_json::Value::Null, |current_metadata| {
                serde_json::json!({
                    "description": crate::app::review_request::strip_attribution(&current_metadata.body),
                    "title": current_metadata.title,
                })
            })
            .to_string();
        let generated_metadata_json = serde_json::json!({
            "description": crate::app::review_request::strip_attribution(generated_description),
            "title": generated_title,
        })
        .to_string();
        let template = ReviewRequestMetadataPromptTemplate {
            current_metadata: &current_metadata_json,
            generated_metadata: &generated_metadata_json,
        };

        // This template writes borrowed strings into a `String`, whose
        // formatter cannot fail. A blank prompt still degrades safely to a
        // rejected evaluation if that invariant ever changes.
        template.render().unwrap_or_default()
    }

    /// Rejects changes to existing nonblank lines, code blocks, or inline-code
    /// spans, including delimiters, significant whitespace, and
    /// code/comment context. Intact blocks and spans may move between
    /// sections.
    fn validate_preserved_review_content(
        current_description: &str,
        desired_description: &str,
    ) -> Result<(), SessionError> {
        if let Some(reference) = Self::review_references(current_description)
            .into_iter()
            .find(|reference| !desired_description.contains(reference))
        {
            return Err(SessionError::Workflow(format!(
                "Review-request metadata evaluation omitted current reference `{reference}`"
            )));
        }

        let mut desired_lines = HashMap::<_, usize>::new();
        for line in crate::app::review_request::markdown_lines(desired_description) {
            *desired_lines.entry(line).or_default() += 1;
        }
        if let Some((content, _)) = crate::app::review_request::markdown_lines(current_description)
            .filter(|(line, _)| !line.trim().is_empty())
            .find(|line| {
                if let Some(count) = desired_lines.get_mut(line).filter(|count| **count > 0) {
                    *count -= 1;

                    return false;
                }

                true
            })
        {
            return Err(SessionError::Workflow(format!(
                "Review-request metadata evaluation omitted current content `{content}`"
            )));
        }

        for (kind, mut desired_spans, current_spans) in [
            (
                "code block",
                Self::review_code_blocks(desired_description),
                Self::review_code_blocks(current_description),
            ),
            (
                "inline-code span",
                crate::app::review_request::inline_code_spans(desired_description),
                crate::app::review_request::inline_code_spans(current_description),
            ),
        ] {
            for span in current_spans {
                if let Some(index) = desired_spans
                    .iter()
                    .position(|candidate| *candidate == span)
                {
                    desired_spans.remove(index);
                } else {
                    return Err(SessionError::Workflow(format!(
                        "Review-request metadata evaluation changed an existing Markdown {kind}"
                    )));
                }
            }
        }

        Ok(())
    }

    /// Retains the original Markdown source, rather than rendered code text,
    /// so fences, internal blank lines, and indentation remain significant.
    fn review_code_blocks(description: &str) -> Vec<&str> {
        crate::app::review_request::code_block_ranges(description)
            .into_iter()
            .map(|range| description[range].trim_end_matches('\n'))
            .collect()
    }

    /// Extracts URLs and numeric `#123` issue references from one description.
    fn review_references(description: &str) -> Vec<&str> {
        description
            .split(|character: char| {
                character.is_whitespace()
                    || matches!(character, '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'')
            })
            .map(|token| {
                token.trim_matches(|character: char| matches!(character, ',' | '.' | ';' | ':'))
            })
            .filter(|token| {
                token.starts_with("https://")
                    || token.starts_with("http://")
                    || token.strip_prefix('#').is_some_and(|number| {
                        !number.is_empty()
                            && number.chars().all(|character| character.is_ascii_digit())
                    })
            })
            .collect()
    }

    /// Selects follow-up commits once the session branch is published and the
    /// evolving session commit otherwise.
    ///
    /// # Errors
    /// Returns an error when the published branch reference cannot be loaded.
    pub(crate) async fn session_commit_mode<'a>(
        db: &AppRepositories,
        session_id: &str,
        base_branch: &'a str,
    ) -> Result<SessionCommitMode<'a>, SessionError> {
        let published_upstream_ref = db
            .sessions()
            .load_session_published_upstream_ref(session_id)
            .await?;

        Ok(if published_upstream_ref.is_some() {
            SessionCommitMode::FollowUp
        } else {
            SessionCommitMode::Evolving { base_branch }
        })
    }

    /// Generates a commit message through an injected one-shot client and
    /// commits the pending changes as `mode` selects.
    ///
    /// An evolving commit describes the cumulative session diff and refines
    /// the existing session message. A follow-up commit describes only the
    /// changes pending on top of `HEAD`. Input-limit failures retry with the
    /// matching changed filenames and the bounded user/assistant transcript,
    /// sharing the primary call budget. `git` pairs the Git boundary with the
    /// runner of the repository's commit hooks.
    ///
    /// # Errors
    /// Returns an error if the worktree is clean, the diff cannot be
    /// generated, commit-message generation fails, or the git commit cannot be
    /// created/amended.
    pub(crate) async fn commit_session_changes(
        git: (&dyn GitClient, Arc<dyn git::CommitHookRunner>),
        folder: &Path,
        mode: SessionCommitMode<'_>,
        agent_settings: (
            AgentSelection,
            ReasoningLevel,
            crate::domain::agent::SpeedMode,
        ),
        run_client: &dyn RunClient,
        include_coauthored_by_agentty: bool,
        transcript: &Mutex<SessionTranscript>,
    ) -> Result<SessionCommitOutcome, SessionError> {
        let (git_client, commit_hooks) = git;
        let (session_agent, reasoning_level, speed_mode) = agent_settings;
        let speed_mode = setting::normalized_speed_mode(session_agent, speed_mode);
        let folder = folder.to_path_buf();
        if git_client.is_worktree_clean(folder.clone()).await? {
            return Err(SessionError::Workflow(
                "Nothing to commit: no changes detected".to_string(),
            ));
        }

        let evidence_base = mode.evidence_base();
        let follow_up = mode.is_follow_up();
        let diff = Span::child("commit.diff")
            .run(
                git_client.diff(folder.clone(), evidence_base.to_string()),
                |_| Outcome::Failed,
            )
            .await?;
        let has_session_commit = !follow_up
            && git_client
                .has_commits_since(folder.clone(), evidence_base.to_string())
                .await?;
        let current_commit_message = if has_session_commit {
            git_client.head_commit_message(folder.clone()).await?
        } else {
            None
        };
        let user_requests = Self::commit_user_requests(transcript);
        let call_budget = ag_contracts::ProviderCallBudget::new(COMMIT_MESSAGE_MAX_PROVIDER_CALLS);
        let generated_commit_message = Self::generate_session_commit_message_with_client(
            folder.as_path(),
            (session_agent, reasoning_level, speed_mode),
            diff.as_str(),
            (
                current_commit_message.as_deref(),
                &user_requests,
                &call_budget,
            ),
            run_client,
            (include_coauthored_by_agentty, mode.node_worktree()),
            CommitPromptEvidence {
                fallback: false,
                follow_up,
            },
        )
        .await;
        let generated_commit_message = match generated_commit_message {
            Err(error) if is_input_size_error(&error) => {
                call_budget.ensure_available()?;
                let changed_files = git_client
                    .diff_changed_files(folder.clone(), evidence_base.to_string())
                    .await?;
                let fallback_context = super::commit_context::fallback(
                    &changed_files,
                    &transcript
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );

                Self::generate_session_commit_message_with_client(
                    folder.as_path(),
                    (session_agent, reasoning_level, speed_mode),
                    &fallback_context,
                    (
                        current_commit_message.as_deref(),
                        &user_requests,
                        &call_budget,
                    ),
                    run_client,
                    (include_coauthored_by_agentty, mode.node_worktree()),
                    CommitPromptEvidence {
                        fallback: true,
                        follow_up,
                    },
                )
                .await?
            }
            result => result?,
        };

        let commit = mode.commit(
            git_client,
            folder.clone(),
            generated_commit_message.clone(),
            commit_hooks,
        );
        Span::child("commit.git")
            .run(commit, |_| Outcome::Failed)
            .await?;

        let commit_hash = git_client.head_short_hash(folder).await?;

        Ok(SessionCommitOutcome {
            commit_hash,
            commit_message: generated_commit_message,
            is_follow_up: follow_up,
        })
    }

    /// Loads one message covering every session-branch commit beyond
    /// `base_branch`, or `None` when the branch has no such commit.
    ///
    /// An unpublished branch holds only the evolving session commit, whose
    /// message is returned unchanged. A published branch can also hold
    /// follow-up commits, whose titles are listed below that message.
    ///
    /// # Errors
    /// Returns an error when the branch commits cannot be read.
    pub(crate) async fn session_branch_commit_message(
        git_client: &dyn GitClient,
        folder: std::path::PathBuf,
        base_branch: String,
    ) -> Result<Option<String>, SessionError> {
        let commit_messages = git_client
            .commit_messages_since(folder, base_branch)
            .await?;

        Ok(cumulative_commit_message(&commit_messages))
    }

    /// Retains the original request and recent user steering within a fixed
    /// budget. Assistant claims are deliberately excluded from this
    /// preference context.
    fn commit_user_requests(transcript: &Mutex<SessionTranscript>) -> String {
        const MAX_REQUEST_BYTES: usize = 2_000;
        const MAX_REQUESTS: usize = 5;
        let transcript = transcript
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let requests = transcript
            .messages()
            .iter()
            .filter(|message| message.kind == SessionMessageKind::UserPrompt)
            .collect::<Vec<_>>();
        let mut selected = Vec::new();
        for (index, message) in requests.iter().enumerate() {
            if index != 0 && index < requests.len().saturating_sub(MAX_REQUESTS - 1) {
                continue;
            }
            let prefix = super::prompt_context::json_prefix(&message.content, MAX_REQUEST_BYTES);
            selected.push(serde_json::json!({
                "content": prefix,
                "truncated": prefix.len() < message.content.len(),
            }));
        }

        serde_json::json!({"user_requests": selected, "omitted_requests": requests.len().saturating_sub(MAX_REQUESTS)}).to_string()
    }

    /// Bounds cumulative change evidence and user intent independently of
    /// commit formatting. Requests provide intent, never proof of completed
    /// work.
    pub(crate) fn review_request_evidence(
        diff: &str,
        commit_body: &str,
        transcript: &Mutex<SessionTranscript>,
    ) -> String {
        serde_json::json!({
            "cumulative_diff": super::commit_context::diff(diff),
            "commit_summary": super::commit_context::excerpt(
                &crate::app::review_request::strip_attribution(commit_body), 3_000),
            "user_intent": Self::commit_user_requests(transcript),
        })
        .to_string()
    }

    /// Renders the session commit-message prompt, submits it to the injected
    /// one-shot client, validates the returned text, and appends the optional
    /// coauthor trailer in code.
    ///
    /// # Errors
    /// Returns an error when prompt rendering fails, the one-shot agent call
    /// fails, or bounded evidence cannot satisfy the provider limit.
    async fn generate_session_commit_message_with_client(
        folder: &Path,
        agent_settings: (
            AgentSelection,
            ReasoningLevel,
            crate::domain::agent::SpeedMode,
        ),
        diff: &str,
        message_context: (Option<&str>, &str, &ag_contracts::ProviderCallBudget),
        run_client: &dyn RunClient,
        (include_coauthored_by_agentty, node_worktree): (bool, Option<&str>),
        evidence: CommitPromptEvidence,
    ) -> Result<String, SessionError> {
        let (session_agent, reasoning_level, speed_mode) = agent_settings;
        let (current_commit_message, user_requests, call_budget) = message_context;
        let preparation = Span::child("commit.context");
        preparation.attribute(
            "agentty.input.bytes",
            i64::try_from(diff.len()).unwrap_or(i64::MAX),
        );
        let bounded_diff = super::commit_context::diff(diff);
        let bounded_message =
            super::commit_context::excerpt(current_commit_message.unwrap_or_default(), 3_000);
        let bounded_message = bounded_message
            .as_str()
            .map_or_else(|| bounded_message.to_string(), str::to_string);
        let prompt = Self::session_commit_message_prompt(
            &bounded_diff,
            Some(&bounded_message),
            user_requests,
            evidence,
        );
        preparation.attribute("agentty.input.compacted", bounded_diff != diff);
        preparation.finish(Outcome::Completed);
        if prompt.len() > crate::app::diff_prompt::PROMPT_BUDGET {
            return Err(SessionError::OneShot(ag_contracts::OneShotError::new(
                "Input exceeds the maximum length of the commit prompt budget",
            )));
        }
        call_budget.ensure_available()?;
        let generation = Span::child(if evidence.fallback {
            "commit.fallback"
        } else {
            "commit.message"
        });
        generation.attribute(
            "agentty.provider.budget.remaining",
            i64::try_from(call_budget.remaining()).unwrap_or(i64::MAX),
        );
        generation.attribute(
            "agentty.input.bytes",
            i64::try_from(prompt.len()).unwrap_or(i64::MAX),
        );
        let submission = generation
            .run(
                ag_worker::in_scope(
                    ag_worker::RunScope {
                        purpose: Some("commit message".to_string()),
                        usage_purpose: Some(UsagePurpose::CommitAssist),
                        ..ag_worker::RunScope::default()
                    },
                    run_client.submit(ag_contracts::OneShotRequest {
                        activity_tx: None,
                        attachments: Vec::new(),
                        execution_policy: ag_contracts::ExecutionPolicy::default(),
                        provider_call_budget: Some(call_budget.clone()),
                        harness: (session_agent.kind()).to_string(),
                        child_pid: None,
                        folder: folder.to_path_buf(),
                        model: (session_agent.model()).as_str().to_string(),
                        permission_mode: ag_contracts::PermissionMode::ReadOnly,
                        prompt,
                        request_kind: ag_contracts::AgentRequestKind::UtilityPrompt,
                        session_turn_kind: ag_protocol::SessionTurnKind::Chat,
                        reasoning_level,
                        speed_mode,
                    }),
                ),
                |_| Outcome::Failed,
            )
            .await?;
        let answer_text = submission.response.to_answer_display_text();
        let trimmed_answer_text = answer_text.trim();
        let validated_message = if trimmed_answer_text.is_empty() {
            fallback_session_commit_message(current_commit_message)
        } else {
            trimmed_answer_text.to_string()
        };
        // A node's branch is published as a pull request later, so its
        // commit carries no mention or issue reference. The host fallback is
        // cleaned too, since a worktree id can spell a reference, and the
        // trailer check runs on the cleaned text, which the host trailer
        // follows byte for byte.
        let validated_message = match node_worktree {
            Some(worktree_id) => ag_session::clean_forge_commit_message(&validated_message)
                .or_else(|| {
                    ag_session::clean_forge_commit_message(&node_fallback_message(worktree_id))
                })
                // The host fallback always holds visible text.
                .unwrap_or_default(),
            None => validated_message,
        };
        validate_generated_commit_message(&validated_message)?;

        Ok(append_agentty_coauthor_trailer(
            validated_message.as_str(),
            include_coauthored_by_agentty,
        ))
    }

    /// Executes one isolated assist prompt and appends a summary of its
    /// observed activity followed by its answer or failure notice to the
    /// session transcript.
    ///
    /// # Errors
    /// Returns an error when the one-shot prompt fails or returns invalid
    /// protocol output.
    pub(crate) async fn run_agent_assist_task(
        input: RunAgentAssistTaskInput,
    ) -> Result<(), SessionError> {
        let (assist_submission, activity) = Self::submit_agent_assist(&input).await;
        let RunAgentAssistTaskInput {
            app_event_tx,
            db,
            id,
            session_update_versions,
            transcript,
            ..
        } = input;
        let (answer_kind, answer_text) = Self::assist_response_message(&assist_submission);
        let activity_summary = activity.summary().render(None);
        for (kind, raw_content) in [
            (
                SessionMessageKind::ActivitySummary,
                activity_summary.as_str(),
            ),
            (answer_kind, answer_text.as_str()),
        ] {
            if raw_content.trim().is_empty() {
                continue;
            }
            Self::append_session_transcript_message(
                &transcript,
                &db,
                &app_event_tx,
                &session_update_versions,
                &id,
                SessionTranscriptMessageAppend { kind, raw_content },
            )
            .await;
        }

        assist_submission?;

        Ok(())
    }

    /// Executes one isolated assist prompt for a graph node's commit and
    /// writes nothing to the session transcript: the node's inspector lists
    /// its attempts, and its failure is the returned error.
    ///
    /// # Errors
    /// Returns an error when the one-shot prompt fails or returns invalid
    /// protocol output.
    pub(crate) async fn run_quiet_agent_assist_task(
        input: RunAgentAssistTaskInput,
    ) -> Result<(), SessionError> {
        let (assist_submission, _activity) = Self::submit_agent_assist(&input).await;
        assist_submission?;

        Ok(())
    }

    /// Submits one isolated assist prompt and collects the activity it
    /// reports meanwhile.
    async fn submit_agent_assist(
        input: &RunAgentAssistTaskInput,
    ) -> (
        Result<ag_contracts::OneShotSubmission, ag_contracts::OneShotError>,
        TurnActivity,
    ) {
        let run_client = ag_worker::scoped_client(
            Arc::clone(&input.run_client),
            ag_worker::RunScope {
                session_id: Some(input.id.clone()),
                purpose: Some("agent assistance".to_string()),
                usage_purpose: Some(input.purpose),
                ..ag_worker::RunScope::default()
            },
        );
        // App-server utilities own a separate temporary runtime. Their PID
        // cleanup must not clear the retained chat runtime's accounting root.
        let assist_child_pid = (!ag_worker::uses_persistent_session(input.session_agent.kind()))
            .then(|| Arc::clone(&input.child_pid));
        let (activity_tx, activity_rx) = mpsc::unbounded_channel();

        tokio::join!(
            run_client.submit(ag_contracts::OneShotRequest {
                activity_tx: Some(activity_tx),
                attachments: Vec::new(),
                execution_policy: ag_contracts::ExecutionPolicy::default(),
                provider_call_budget: None,
                harness: (input.session_agent.kind()).to_string(),
                child_pid: assist_child_pid,
                folder: input.folder.clone(),
                model: (input.session_agent.model()).as_str().to_string(),
                permission_mode: ag_contracts::PermissionMode::AutoEdit,
                prompt: input.prompt.clone(),
                request_kind: ag_contracts::AgentRequestKind::UtilityPrompt,
                session_turn_kind: ag_protocol::SessionTurnKind::Chat,
                reasoning_level: crate::domain::agent::ReasoningLevel::default(),
                speed_mode: crate::domain::agent::SpeedMode::Normal,
            }),
            TurnActivity::collect(activity_rx),
        )
    }

    /// Identifies the attempt's output before its activity footer. Callers
    /// retain the detailed error for their overall workflow failure notice.
    fn assist_response_message(
        submission: &Result<ag_contracts::OneShotSubmission, ag_contracts::OneShotError>,
    ) -> (SessionMessageKind, String) {
        match submission {
            Ok(submission) => (
                SessionMessageKind::AssistantAnswer,
                submission.response.to_answer_display_text(),
            ),
            Err(_) => (
                SessionMessageKind::WorkflowNotice,
                TranscriptNotice::Error.format_line("Agent assistance failed."),
            ),
        }
    }

    /// Persists a status already applied in memory and announces it.
    ///
    /// This bumps the session-update version, emits
    /// [`AppEvent::SessionUpdated`] for targeted snapshot sync, and emits
    /// session/project refresh events for transitions that affect list
    /// snapshots or project session aggregates.
    pub(crate) async fn publish_status(
        clock: &dyn Clock,
        db: &AppRepositories,
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        session_update_versions: &SessionUpdateVersionMap,
        id: &str,
        new: Status,
    ) {
        let timestamp_seconds = unix_timestamp_from_system_time(clock.now_system_time());

        if let Err(error) = db
            .sessions()
            .update_session_status_with_timing_at(id, &new.to_string(), timestamp_seconds)
            .await
        {
            warn!(
                session_id = id,
                status = %new,
                error = %error,
                "failed to persist session status update"
            );
        }
        Self::emit_session_updated(app_event_tx, session_update_versions, id);
        if Self::status_requires_full_refresh(new) {
            Self::send_session_and_project_refresh_events(app_event_tx, id);
        }
    }

    /// Appends one formatted workflow notice to the in-memory transcript and
    /// durable message store, unless the transcript already holds a workflow
    /// notice containing `key`. The check and the in-memory append share one
    /// lock, so concurrent callers add the notice once.
    pub(crate) async fn append_workflow_notice_once(
        transcript: &Arc<Mutex<SessionTranscript>>,
        db: &AppRepositories,
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        session_update_versions: &SessionUpdateVersionMap,
        id: &str,
        key: &str,
        message: &str,
    ) {
        Self::append_live_and_persist_transcript_message(
            transcript,
            id,
            SessionMessageKind::WorkflowNotice,
            message,
            Some(key),
            db.sessions()
                .append_session_message(id, SessionMessageKind::WorkflowNotice, message),
            "failed to persist workflow notice",
        )
        .await;
        Self::emit_session_updated(app_event_tx, session_update_versions, id);
    }

    /// Appends one formatted workflow notice to the in-memory transcript and
    /// durable message store.
    pub(crate) async fn append_workflow_notice(
        transcript: &Arc<Mutex<SessionTranscript>>,
        db: &AppRepositories,
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        session_update_versions: &SessionUpdateVersionMap,
        id: &str,
        message: &str,
    ) {
        Self::append_live_and_persist_transcript_message(
            transcript,
            id,
            SessionMessageKind::WorkflowNotice,
            message,
            None,
            db.sessions()
                .append_session_message(id, SessionMessageKind::WorkflowNotice, message),
            "failed to persist workflow notice",
        )
        .await;
        Self::emit_session_updated(app_event_tx, session_update_versions, id);
    }

    /// Appends one user-authored message that starts no session turn, such
    /// as a workflow reply, to the in-memory transcript and durable message
    /// store.
    pub(crate) async fn append_user_prompt(
        transcript: &Arc<Mutex<SessionTranscript>>,
        db: &AppRepositories,
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        session_update_versions: &SessionUpdateVersionMap,
        id: &str,
        message: &str,
    ) {
        Self::append_live_and_persist_transcript_message(
            transcript,
            id,
            SessionMessageKind::UserPrompt,
            message,
            None,
            db.sessions()
                .append_session_message(id, SessionMessageKind::UserPrompt, message),
            "failed to persist user prompt",
        )
        .await;
        Self::emit_session_updated(app_event_tx, session_update_versions, id);
    }

    /// Persists one workflow notice without exposing it to the live transcript.
    ///
    /// Reducer events use this when a transient status and its durable result
    /// must be swapped in one observable state transition.
    pub(crate) async fn persist_workflow_notice(db: &AppRepositories, id: &str, message: &str) {
        if let Err(error) = db
            .sessions()
            .append_session_message(id, SessionMessageKind::WorkflowNotice, message)
            .await
        {
            warn!(
                session_id = id,
                error = %error,
                "failed to persist workflow notice"
            );
        }
    }

    /// Mirrors a message committed by its owning transaction into live chat.
    ///
    /// Persistence already succeeded; this operation only updates the live
    /// transcript and notifies the reducer.
    pub(crate) fn mirror_session_transcript_message(
        transcript: &Arc<Mutex<SessionTranscript>>,
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        session_update_versions: &SessionUpdateVersionMap,
        id: &str,
        kind: SessionMessageKind,
        content: &str,
    ) {
        transcript
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .append_message(kind, content);
        Self::emit_session_updated(app_event_tx, session_update_versions, id);
    }

    /// Appends one raw user/assistant message to the in-memory transcript and
    /// durable message store.
    pub(crate) async fn append_session_transcript_message(
        transcript: &Arc<Mutex<SessionTranscript>>,
        db: &AppRepositories,
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        session_update_versions: &SessionUpdateVersionMap,
        id: &str,
        message: SessionTranscriptMessageAppend<'_>,
    ) {
        Self::append_live_and_persist_transcript_message(
            transcript,
            id,
            message.kind,
            message.raw_content,
            None,
            db.sessions()
                .append_session_message(id, message.kind, message.raw_content),
            "failed to persist session transcript message",
        )
        .await;
        Self::emit_session_updated(app_event_tx, session_update_versions, id);
    }

    /// Appends one live message before awaiting persistence so the render
    /// snapshot remains current while durable storage is in flight.
    ///
    /// With `once_key`, a transcript that already holds a message of `kind`
    /// containing it gains nothing and persists nothing.
    async fn append_live_and_persist_transcript_message(
        transcript: &Arc<Mutex<SessionTranscript>>,
        id: &str,
        kind: SessionMessageKind,
        content: &str,
        once_key: Option<&str>,
        persistence: impl Future<Output = Result<(), DbError>>,
        persistence_error_message: &'static str,
    ) {
        let should_persist;
        match transcript.lock() {
            Ok(mut transcript) => {
                if once_key.is_some_and(|key| {
                    transcript
                        .messages()
                        .iter()
                        .any(|message| message.kind == kind && message.content.contains(key))
                }) {
                    return;
                }
                should_persist = transcript.should_persist();
                transcript.append_message(kind, content);
            }
            Err(error) => {
                should_persist = error.get_ref().should_persist();
                warn!(
                    session_id = id,
                    error = %error,
                    "failed to lock session transcript buffer"
                );
            }
        }

        if !should_persist {
            return;
        }

        if let Err(error) = persistence.await {
            warn!(
                session_id = id,
                error = %error,
                "{persistence_error_message}"
            );
        }
    }

    /// Emits one running turn's cumulative live usage.
    pub(crate) fn set_session_live_usage(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        key: &crate::domain::session_usage::LiveUsageKey,
        usage: ag_contracts::TurnUsage,
    ) {
        Self::send_app_event(
            app_event_tx,
            AppEvent::SessionUsageUpdated {
                key: key.clone(),
                usage,
            },
            Some(key.session_id.as_str()),
            "SessionUsageUpdated",
        );
    }

    /// Reports that one running turn's live usage ended: the store now
    /// records its usage, or the turn stopped without it.
    pub(crate) fn end_session_live_usage(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        key: &crate::domain::session_usage::LiveUsageKey,
    ) {
        Self::send_app_event(
            app_event_tx,
            AppEvent::SessionUsageRecorded {
                run: Some(key.run.clone()),
                session_id: key.session_id.clone(),
            },
            Some(key.session_id.as_str()),
            "SessionUsageRecorded",
        );
    }

    /// Clears the transient thinking message for one session.
    pub(crate) fn clear_session_progress(app_event_tx: &mpsc::UnboundedSender<AppEvent>, id: &str) {
        Self::set_session_progress(app_event_tx, id, None);
    }

    /// Emits a transient thinking message update for one session.
    pub(crate) fn set_session_progress(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        id: &str,
        progress_message: Option<String>,
    ) {
        Self::send_app_event(
            app_event_tx,
            AppEvent::SessionProgressUpdated {
                progress_message,
                session_id: SessionId::from(id),
            },
            Some(id),
            "SessionProgressUpdated",
        );
    }

    fn status_requires_full_refresh(status: Status) -> bool {
        matches!(
            status,
            Status::InProgress
                | Status::Review
                | Status::Merging
                | Status::Merged
                | Status::Done
                | Status::Canceled
        )
    }

    /// Emits session and project refresh events for persisted lifecycle
    /// changes that can alter both session rows and project aggregates.
    fn send_session_and_project_refresh_events(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        session_id: &str,
    ) {
        Self::send_app_event(
            app_event_tx,
            AppEvent::RefreshSessions,
            Some(session_id),
            "RefreshSessions",
        );
        Self::send_app_event(
            app_event_tx,
            AppEvent::RefreshProjects,
            Some(session_id),
            "RefreshProjects",
        );
    }

    /// Emits one app event and warns when the reducer side has already shut
    /// down.
    fn send_app_event(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        event: AppEvent,
        session_id: Option<&str>,
        event_name: &str,
    ) {
        if app_event_tx.send(event).is_err() {
            if let Some(session_id) = session_id {
                warn!(
                    session_id = session_id,
                    event = event_name,
                    "failed to send app event because the receiver is closed"
                );
            } else {
                warn!(
                    event = event_name,
                    "failed to send app event because the receiver is closed"
                );
            }
        }
    }
}

/// Removes the Agentty coauthor trailer from one commit message so prompt
/// continuity and test-mode reuse operate on body/title content only.
fn strip_agentty_coauthor_trailer(commit_message: &str) -> String {
    commit_message
        .lines()
        .filter(|line| line.trim() != SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Combines the evolving session commit message with the titles of later
/// follow-up commits so one message covers the whole branch.
///
/// Messages are ordered oldest first. Follow-up titles become `-` bullets
/// below the session message, and Agentty's coauthor trailer stays last.
fn cumulative_commit_message(commit_messages: &[String]) -> Option<String> {
    let (session_message, follow_up_messages) = commit_messages.split_first()?;
    let follow_up_titles = follow_up_messages
        .iter()
        .filter_map(|message| message.lines().map(str::trim).find(|line| !line.is_empty()))
        .map(|title| format!("- {title}"))
        .collect::<Vec<_>>();
    if follow_up_titles.is_empty() {
        return Some(session_message.clone());
    }

    let has_coauthor_trailer = commit_messages.iter().any(|message| {
        message
            .lines()
            .any(|line| line.trim() == SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER)
    });
    let session_message = strip_agentty_coauthor_trailer(session_message);
    let session_message = session_message.trim();
    let ends_with_bullet = session_message
        .lines()
        .last()
        .is_some_and(|line| line.trim_start().starts_with("- "));
    let separator = if ends_with_bullet { "\n" } else { "\n\n" };
    let message = format!(
        "{session_message}{separator}{}",
        follow_up_titles.join("\n")
    );

    Some(append_agentty_coauthor_trailer(
        &message,
        has_coauthor_trailer,
    ))
}

/// Returns a deterministic fallback commit message when protocol `answer` text
/// is blank.
///
/// Prefers the first non-empty continuity line (without trailer noise) when
/// available and otherwise falls back to a generic session-update title.
fn fallback_session_commit_message(current_commit_message: Option<&str>) -> String {
    let stripped_current_commit_message =
        current_commit_message.map_or_default(strip_agentty_coauthor_trailer);
    if stripped_current_commit_message.trim().is_empty() {
        return "Apply session updates".to_string();
    }

    stripped_current_commit_message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Apply session updates")
        .to_string()
}

/// Validates generated commit-message output before git commit creation.
///
/// # Errors
/// Returns an error when the generated message already contains the Agentty
/// coauthor trailer, which is appended by code instead of model output.
fn validate_generated_commit_message(commit_message: &str) -> Result<(), SessionError> {
    if commit_message
        .lines()
        .any(|line| line.trim() == SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER)
    {
        return Err(SessionError::Workflow(
            "Session commit message model must not emit the Agentty coauthor trailer".to_string(),
        ));
    }

    Ok(())
}

/// Returns whether `message`, the full message of a node worktree commit,
/// is one the host could have committed: in its cleaned form, alone or
/// followed by a blank line and Agentty's trailer.
pub(super) fn is_clean_node_commit_message(message: &str) -> bool {
    ag_session::is_clean_node_commit_message(message, SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER)
}

/// Returns the message a node worktree commit takes when its own cleans to
/// nothing, naming the start of the worktree's id.
pub(super) fn node_fallback_message(worktree_id: &str) -> String {
    format!(
        "Update node {}",
        worktree_id.chars().take(8).collect::<String>()
    )
}

/// Appends the Agentty coauthor trailer when the project setting enables it.
fn append_agentty_coauthor_trailer(
    commit_message: &str,
    include_coauthored_by_agentty: bool,
) -> String {
    let trimmed_commit_message = commit_message.trim().to_string();

    if !include_coauthored_by_agentty || trimmed_commit_message.is_empty() {
        return trimmed_commit_message;
    }

    format!("{trimmed_commit_message}\n\n{SESSION_COMMIT_COAUTHORED_BY_AGENTTY_TRAILER}")
}

/// Returns true when a commit-generation error indicates a failed app-server
/// one-shot flow due to provider input-size or context limits.
fn is_input_size_error(error: &SessionError) -> bool {
    match error {
        SessionError::OneShot(error) => ag_contracts::is_input_size_error(&error.to_string()),
        SessionError::Workflow(message) => ag_contracts::is_input_size_error(message),
        _ => false,
    }
}

/// Returns a commit-assist error compacted for prompt context when the
/// model-reported context window has already been exceeded.
///
/// The helper keeps both the head and tail of the error text and inserts a
/// small marker between them so critical diagnostics and retry details remain
/// visible while trimming duplicated or excessive payload.
fn compact_commit_error_for_assist(commit_error: &str) -> String {
    if !ag_contracts::is_input_size_error(commit_error) {
        return commit_error.to_string();
    }

    if commit_error.chars().count() <= AUTO_COMMIT_ERROR_TRUNCATION_LIMIT {
        return commit_error.to_string();
    }

    let half_limit = AUTO_COMMIT_ERROR_TRUNCATION_LIMIT / 2;
    let error_head = commit_error.chars().take(half_limit).collect::<String>();
    let error_tail = commit_error
        .chars()
        .rev()
        .take(half_limit)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>();

    format!("{error_head}\n\n{AUTO_COMMIT_ERROR_TRUNCATED_SECTION_MARKER}\n\n{error_tail}")
}

#[cfg(test)]
#[path = "task_test.rs"]
mod tests;
