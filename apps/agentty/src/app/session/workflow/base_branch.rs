//! Guard against a Harness turn moving its session's base branch.
//!
//! The native sandbox keeps Git metadata read-only, but where it cannot run,
//! session commands run without it and may write Git references in the
//! shared repository. Moving the base under the session would hide the
//! session's changes from the review diff that Agentty commits, merges, and
//! pushes from, so every Harness turn that is followed by commit or publish
//! effects records the base before it runs and withholds those effects when
//! it moved. A session turn keeps its response, because the Harness keeps the
//! turn in its own history either way; task, graph, and rebase-assist turns
//! fail. It does not check where the worktree's `HEAD` points, as Agentty
//! does not for agent CLIs either.
//!
//! The scope also names the commit the session forked from its base, which
//! Harness turns pin their diffs to.

use std::path::Path;

use ag_contracts::{AgentError, BaseCommit};
use ag_git::GitClient;

use crate::app::session::SessionError;
use crate::domain::agent::AgentKind;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::infra::db::{AppRepositories, DbError};

/// The session and repository whose base branch a turn must leave in place.
pub(super) struct BaseBranchScope<'a> {
    pub(super) db: &'a AppRepositories,
    pub(super) folder: &'a Path,
    pub(super) git_client: &'a dyn GitClient,
    pub(super) session_id: &'a str,
}

impl BaseBranchScope<'_> {
    /// Returns the commit a Harness turn by `agent` compares its diffs
    /// against: where the session branch forked from its recorded base
    /// branch, which is the commit its worktree started from until a sync
    /// rebases it. New commits on the base branch leave it in place, so the
    /// turn's diff shows only the session's changes, as the review diff
    /// does.
    ///
    /// Returns `None` for agents other than Harness, which read diffs
    /// themselves, and when the base cannot be read or shares no history
    /// with the session: the turn then runs without diffs.
    pub(super) async fn fork_point(&self, agent: AgentKind) -> Option<BaseCommit> {
        let reference = self.harness_base_branch(agent).await.ok().flatten()?;

        self.git_client
            .merge_base(self.folder.to_path_buf(), "HEAD".to_string(), reference)
            .await
            .ok()
            .map(BaseCommit::new)
    }

    /// Reads the session's recorded base branch for a turn by `agent`:
    /// `None` for agents other than Harness, which Agentty does not guard,
    /// and for a session without a recorded base.
    ///
    /// # Errors
    /// Returns an error when the session's base cannot be read.
    async fn harness_base_branch(&self, agent: AgentKind) -> Result<Option<String>, DbError> {
        if agent != AgentKind::Harness {
            return Ok(None);
        }

        self.db
            .sessions()
            .get_session_base_branch(self.session_id)
            .await
    }
}

/// The base branch commit captured before a Harness turn, resolved the way
/// the review diff resolves the session's recorded base.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct BaseBranchSnapshot {
    commit: String,
    reference: String,
}

impl BaseBranchSnapshot {
    /// Captures the base before a turn run by `agent`: `None` for agents
    /// other than Harness and for a session without a recorded base.
    ///
    /// # Errors
    /// Returns an error when the recorded base cannot be read or no longer
    /// resolves, for example because an earlier turn deleted it, so the turn
    /// never runs on a base Agentty cannot check.
    pub(super) async fn capture(
        scope: &BaseBranchScope<'_>,
        agent: AgentKind,
    ) -> Result<Option<Self>, SessionError> {
        let Some(reference) = scope.harness_base_branch(agent).await? else {
            return Ok(None);
        };
        let commit = scope
            .git_client
            .ref_hash(scope.folder.to_path_buf(), reference.clone())
            .await
            .map_err(|error| {
                SessionError::Workflow(format!(
                    "The base branch `{reference}` does not resolve ({error}), so Agentty does \
                     not run Harness commands that it would commit or publish on top of it. \
                     Restore the branch in the repository, then send the prompt again."
                ))
            })?;

        Ok(Some(Self { commit, reference }))
    }

    /// Fails a successful turn that moved or deleted the base `snapshot`
    /// recorded, so Agentty commits, reviews, and publishes nothing on top
    /// of it; a turn without a snapshot passes unchanged. `turn_result` is
    /// the turn's result, or `Ok(())` to check a turn whose result its
    /// caller keeps.
    ///
    /// # Errors
    /// Returns the turn's own error, or a backend error naming the moved
    /// base and how to restore it.
    pub(super) async fn verify<T>(
        snapshot: Option<&Self>,
        scope: &BaseBranchScope<'_>,
        turn_result: Result<T, AgentError>,
    ) -> Result<T, AgentError> {
        let result = turn_result?;
        if let Some(moved) = Self::moved(snapshot, scope).await {
            return Err(AgentError::Backend(format!(
                "The base branch `{reference}` moved during this turn, so Agentty stopped before \
                 committing or publishing the session. {restore} If you moved it yourself, send \
                 the prompt again.",
                reference = moved.reference,
                restore = moved.restore_hint(),
            )));
        }

        Ok(result)
    }

    /// Returns `snapshot` when the base it recorded moved or no longer
    /// resolves; `None` when it is unchanged or there is no snapshot.
    pub(super) async fn moved<'a>(
        snapshot: Option<&'a Self>,
        scope: &BaseBranchScope<'_>,
    ) -> Option<&'a Self> {
        let snapshot = snapshot?;
        let current = scope
            .git_client
            .ref_hash(scope.folder.to_path_buf(), snapshot.reference.clone())
            .await
            .ok();

        (current.as_deref() != Some(snapshot.commit.as_str())).then_some(snapshot)
    }

    /// Returns the transcript notice for a completed session turn whose
    /// response Agentty kept although the base moved, without committing or
    /// publishing its changes.
    pub(super) fn moved_notice(&self) -> String {
        TranscriptNotice::CommitWarning.format(format!(
            "The base branch `{reference}` moved during this turn, so Agentty kept the response \
             but did not commit or publish the session's changes. {restore} Agentty commits the \
             changes after the next turn.",
            reference = self.reference,
            restore = self.restore_hint(),
        ))
    }

    /// Explains how to restore the base when the session's commands moved it.
    fn restore_hint(&self) -> String {
        format!(
            "If the session's commands moved it, restore it to `{commit}` in the repository, for \
             example with `git branch --force {reference} {commit}` for a local branch.",
            reference = self.reference,
            commit = self.commit,
        )
    }
}

#[cfg(test)]
#[path = "base_branch_test.rs"]
mod tests;
