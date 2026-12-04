//! `GitHub` changes to how one pull request is reviewed: marking a draft
//! ready for review and changing its base branch.

use super::GitHubReviewRequestAdapter;
use crate::{
    ForgeCommand, ForgeFuture, ForgeKind, ForgeRemote, ReviewRequestError, ReviewRequestOperations,
    is_branch_name,
};

impl GitHubReviewRequestAdapter {
    /// Builds the `gh pr edit --base` command that makes `target_branch` the
    /// base branch of one pull request.
    ///
    /// # Errors
    /// Returns [`ReviewRequestError::OperationFailed`] when `display_id` is
    /// not `#` and digits, or `target_branch` is not a valid branch name
    /// (blank, or starting with `-` so `gh` could read it as an option).
    pub(crate) fn retarget_command(
        remote: &ForgeRemote,
        display_id: &str,
        target_branch: &str,
    ) -> Result<ForgeCommand, ReviewRequestError> {
        let pull_request_number = Self::parse_display_id(display_id)?;
        if !is_branch_name(target_branch) {
            return Err(ReviewRequestError::OperationFailed {
                forge_kind: ForgeKind::GitHub,
                message: format!(
                    "invalid pull-request base branch: `{}`",
                    target_branch.escape_debug()
                ),
            });
        }

        Ok(Self::github_command(
            remote,
            vec![
                "pr".to_string(),
                "edit".to_string(),
                pull_request_number,
                "--repo".to_string(),
                Self::repository(remote),
                "--base".to_string(),
                target_branch.to_string(),
            ],
        ))
    }

    /// Marks one pull request ready for review after authentication.
    pub(crate) fn mark_authenticated_ready_for_review(
        &self,
        remote: ForgeRemote,
        pull_request_number: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            Self::mark_pull_request_ready(&operations, &remote, &pull_request_number).await
        })
    }

    /// Runs one `gh pr edit --base` command from
    /// [`retarget_command`](Self::retarget_command) after authentication.
    pub(crate) fn retarget_authenticated_review_request(
        &self,
        remote: ForgeRemote,
        command: ForgeCommand,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            operations
                .run_review_command(&remote, command, "change pull-request base branch")
                .await?;

            Ok(())
        })
    }

    /// Marks one pull request ready for review with `gh pr ready`, as
    /// [`mark_ready_for_review`](crate::ReviewRequestClient::mark_ready_for_review)
    /// does and a draft's merge does first.
    pub(super) async fn mark_pull_request_ready(
        operations: &ReviewRequestOperations,
        remote: &ForgeRemote,
        pull_request_number: &str,
    ) -> Result<(), ReviewRequestError> {
        operations
            .run_review_command(
                remote,
                Self::ready_for_review_command(remote, pull_request_number),
                "mark pull request ready for review",
            )
            .await?;

        Ok(())
    }
}
