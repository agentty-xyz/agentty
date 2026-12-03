//! Live record of the steps of graph nodes' automatic commits.
//!
//! A node's commit runs through the session's post-turn effects, but its
//! steps belong to the node: the graph inspector shows them beside it, and
//! the session chat, transcript, and status line stay with the session's own
//! work. The chat gets one outcome line when the commit settles.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use ag_git::PRE_COMMIT_HOOK_LABEL;
use tokio::sync::mpsc;

use crate::app::AppEvent;
use crate::app::orchestration_event::cleaned_excerpt;
use crate::app::service::SessionUpdateVersionMap;
use crate::app::session::SessionTaskService;
use crate::domain::node_commit::{NodeCommitAttempt, NodeCommitProgress, NodeCommitStep};
use crate::domain::session_message::SessionTranscript;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::infra::db::AppRepositories;

/// What a commit's failure says when the `pre-commit` hook cannot run for
/// want of a tool, which only the environment can fix.
pub(crate) const HOOK_ENVIRONMENT_PROBLEM: &str =
    "the `pre-commit` hook cannot run here, which is an environment problem";

/// Longest first error line a node's commit lists or reports, in bytes.
const ERROR_LINE_MAX_BYTES: usize = 200;

/// The first line of `error` that says something, cleaned as any excerpt of
/// a node's output is: without hidden characters or credentials, and cut to
/// a bounded length.
fn first_error_line(error: &str) -> String {
    // Cleaning first lets its line breaks and hidden characters decide what
    // the first line is, and redacts a credential before any cut.
    let cleaned = cleaned_excerpt(error, usize::MAX);
    let line = cleaned
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no output");

    cleaned_excerpt(line, ERROR_LINE_MAX_BYTES)
}

/// What a failed node commit says about itself: the `pre-commit` hook that
/// rejected the changes with the first line of its output, or else the first
/// line of the failure.
pub(crate) fn commit_failure_summary(error: &str) -> String {
    // A rejected hook's error is its label, then the hook's output.
    match error.split_once(&format!("{PRE_COMMIT_HOOK_LABEL}: ")) {
        Some((before, output)) if before.contains(HOOK_ENVIRONMENT_PROBLEM) => {
            format!("{HOOK_ENVIRONMENT_PROBLEM}: {}", first_error_line(output))
        }
        Some((_, output)) => {
            format!("the `pre-commit` hook failed: {}", first_error_line(output))
        }
        None => first_error_line(error),
    }
}

/// A node's commit: its session, graph, and node id.
type CommitKey = (String, String, String);

/// Commits in flight per session, graph, and node, shared by the workers
/// that run them and the views that show them.
#[derive(Clone, Default)]
pub(crate) struct NodeCommitRegistry {
    commits: Arc<Mutex<HashMap<CommitKey, NodeCommitProgress>>>,
}

impl NodeCommitRegistry {
    /// The commits in flight of the nodes of graph `graph_id` of
    /// `session_id`, by node id.
    pub(crate) fn of_graph(
        &self,
        session_id: &str,
        graph_id: &str,
    ) -> BTreeMap<String, NodeCommitProgress> {
        self.commits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|((session, graph, _), _)| session == session_id && graph == graph_id)
            .map(|((_, _, node), progress)| (node.clone(), progress.clone()))
            .collect()
    }

    fn update(&self, key: CommitKey, change: impl FnOnce(&mut NodeCommitProgress)) {
        change(
            self.commits
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(key)
                .or_insert_with(NodeCommitProgress::start),
        );
    }

    fn remove(&self, key: &CommitKey) {
        self.commits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
    }
}

/// Where one node's commit reports its steps: its entry of the registry,
/// the session update that tells open views to read it, and the session's
/// own chat, which gets the outcome line of a failure.
#[derive(Clone)]
pub(crate) struct NodeCommitSteps {
    app_event_tx: mpsc::UnboundedSender<AppEvent>,
    chat: Arc<Mutex<SessionTranscript>>,
    db: AppRepositories,
    graph_id: String,
    node_id: String,
    registry: NodeCommitRegistry,
    session_id: String,
    session_update_versions: SessionUpdateVersionMap,
}

impl NodeCommitSteps {
    /// Reports the commit of node `node_id` of graph `graph_id` of session
    /// `session_id` into `registry`, and its failure into the session's
    /// `chat` and `db`.
    pub(crate) fn new(
        registry: NodeCommitRegistry,
        (session_id, graph_id, node_id): (&str, &str, &str),
        (app_event_tx, session_update_versions): (
            mpsc::UnboundedSender<AppEvent>,
            SessionUpdateVersionMap,
        ),
        (db, chat): (AppRepositories, Arc<Mutex<SessionTranscript>>),
    ) -> Self {
        Self {
            app_event_tx,
            chat,
            db,
            graph_id: graph_id.to_string(),
            node_id: node_id.to_string(),
            registry,
            session_id: session_id.to_string(),
            session_update_versions,
        }
    }

    /// The node whose commit this is.
    pub(crate) fn node_id(&self) -> &str {
        &self.node_id
    }

    /// The session's own chat, apart from the node's transcript.
    pub(crate) fn chat(&self) -> &Arc<Mutex<SessionTranscript>> {
        &self.chat
    }

    /// Records that the commit started, or that it tries again after an
    /// assistance run, keeping the attempts that failed.
    pub(crate) fn committing(&self) {
        self.registry.update(self.key(), |progress| {
            progress.step = NodeCommitStep::Committing;
        });
        self.announce();
    }

    /// Records that attempt `number` of `max_attempts` failed with `error`,
    /// of which only the first line is kept, and that an assistance run now
    /// repairs it.
    pub(crate) fn attempt_failed(&self, (number, max_attempts): (usize, usize), error: &str) {
        let error = first_error_line(error);
        self.registry.update(self.key(), |progress| {
            progress.attempts.push(NodeCommitAttempt {
                error,
                max_attempts,
                number,
            });
            progress.step = NodeCommitStep::Resolving {
                attempt: number,
                max_attempts,
            };
        });
        self.announce();
    }

    /// Says in the session chat, in one line, that the commit failed and
    /// why: the failed hook and the first line of its error, as `summary`
    /// has them.
    pub(crate) async fn report_failure(&self, summary: &str) {
        let message = TranscriptNotice::CommitError.format(self.failure_message(summary));
        SessionTaskService::append_workflow_notice(
            &self.chat,
            &self.db,
            &self.app_event_tx,
            &self.session_update_versions,
            &self.session_id,
            &message,
        )
        .await;
    }

    /// The failure of the commit in words, which also fails the node.
    pub(crate) fn failure_message(&self, summary: &str) -> String {
        format!("Node `{}` could not be committed: {summary}", self.node_id)
    }

    /// Records that the commit settled, whatever its outcome, when the
    /// returned guard drops.
    pub(crate) fn settle_on_drop(&self) -> CommitSettled {
        CommitSettled(self.clone())
    }

    fn finish(&self) {
        self.registry.remove(&self.key());
        self.announce();
    }

    fn key(&self) -> CommitKey {
        (
            self.session_id.clone(),
            self.graph_id.clone(),
            self.node_id.clone(),
        )
    }

    fn announce(&self) {
        SessionTaskService::emit_session_updated(
            &self.app_event_tx,
            &self.session_update_versions,
            &self.session_id,
        );
    }
}

/// Ends a node's commit in the registry when it drops.
pub(crate) struct CommitSettled(NodeCommitSteps);

impl Drop for CommitSettled {
    fn drop(&mut self) {
        self.0.finish();
    }
}

#[cfg(test)]
#[path = "node_commit_test.rs"]
mod tests;
