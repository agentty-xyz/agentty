//! `GitLab` changes to how one merge request is reviewed: marking a draft
//! ready for review and changing its target branch.

use serde::Deserialize;

use super::GitLabReviewRequestAdapter;
use crate::{
    ForgeCommand, ForgeFuture, ForgeKind, ForgeRemote, ReviewRequestError, is_branch_name,
    map_parse_error,
};

impl GitLabReviewRequestAdapter {
    /// Builds the `glab mr update --target-branch` command that makes
    /// `target_branch` the target branch of one merge request.
    ///
    /// Seen with `glab` 1.133.0 on GitLab 19.7.0-pre on 2026-12-04: a merge
    /// that removes its source branch (`--remove-source-branch`, the API's
    /// `should_remove_source_branch`) retargets a merge request built on that
    /// branch to the default branch; one that keeps the branch leaves it aimed
    /// at the merged branch until `glab mr update <n> --target-branch main`
    /// retargets it, printing `✓ set target branch to "main"`.
    ///
    /// # Errors
    /// Returns [`ReviewRequestError::OperationFailed`] when `display_id` is
    /// not `!` and digits, or `target_branch` is not a valid branch name
    /// (blank, or starting with `-` so `glab` could read it as an option).
    pub(crate) fn retarget_command(
        remote: &ForgeRemote,
        display_id: &str,
        target_branch: &str,
    ) -> Result<ForgeCommand, ReviewRequestError> {
        let merge_request_iid = Self::parse_display_id(display_id)?;
        if !is_branch_name(target_branch) {
            return Err(ReviewRequestError::OperationFailed {
                forge_kind: ForgeKind::GitLab,
                message: format!(
                    "invalid merge-request target branch: `{}`",
                    target_branch.escape_debug()
                ),
            });
        }

        Ok(Self::gitlab_command(
            remote,
            "glab",
            vec![
                "mr".to_string(),
                "update".to_string(),
                merge_request_iid,
                "--repo".to_string(),
                remote.web_url.clone(),
                "--target-branch".to_string(),
                target_branch.to_string(),
                "--yes".to_string(),
            ],
        ))
    }

    /// Marks one merge request ready for review after authentication, then
    /// reads it back, since `glab` reports success for a title it cannot
    /// strip a draft marker from.
    ///
    /// Seen with `glab` 1.133.0 on GitLab 19.7.0-pre on 2026-12-04: `glab mr
    /// create --draft` titles the merge request `Draft: <title>` and sets
    /// `draft`; `glab mr update <n> --ready` removes the prefix and `--draft`
    /// adds it, and each prints `- Updating merge request !<n>`, `✓ marked as
    /// ready` or `✓ marked as Draft`, and the URL, whether or not the state
    /// changes.
    pub(crate) fn mark_authenticated_ready_for_review(
        &self,
        remote: ForgeRemote,
        merge_request_iid: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            operations
                .run_review_command(
                    &remote,
                    Self::ready_for_review_command(&remote, &merge_request_iid),
                    "mark merge request ready for review",
                )
                .await?;
            let view_output = operations
                .run_review_command(
                    &remote,
                    Self::view_command(&remote, &merge_request_iid),
                    "verify merge request is ready for review",
                )
                .await?;
            let is_draft = map_parse_error(
                ForgeKind::GitLab,
                Self::parse_draft_response(&view_output.stdout),
            )?;
            if is_draft {
                return Err(ReviewRequestError::OperationFailed {
                    forge_kind: ForgeKind::GitLab,
                    message: format!(
                        "merge request !{merge_request_iid} is still a draft after marking it \
                         ready for review"
                    ),
                });
            }

            Ok(())
        })
    }

    /// Runs one `glab mr update --target-branch` command from
    /// [`retarget_command`](Self::retarget_command) after authentication.
    pub(crate) fn retarget_authenticated_review_request(
        &self,
        remote: ForgeRemote,
        command: ForgeCommand,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            operations
                .run_review_command(&remote, command, "change merge-request target branch")
                .await?;

            Ok(())
        })
    }

    /// Builds the `glab mr update --ready` command that marks a draft merge
    /// request ready for review.
    pub(crate) fn ready_for_review_command(
        remote: &ForgeRemote,
        merge_request_iid: &str,
    ) -> ForgeCommand {
        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "mr".to_string(),
                "update".to_string(),
                merge_request_iid.to_string(),
                "--repo".to_string(),
                remote.web_url.clone(),
                "--ready".to_string(),
                "--yes".to_string(),
            ],
        )
    }

    /// Parses whether a merge request is still a draft from a `glab mr view
    /// --output json` response. A response without the `draft` field is an
    /// error, so an unreadable answer is never taken as ready.
    fn parse_draft_response(stdout: &str) -> Result<bool, String> {
        let merge_request: GitLabDraftResponse = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitLab merge-request view response: {error}"))?;

        Ok(merge_request.draft)
    }
}

/// The draft flag of the merge-request JSON returned by `glab mr view`.
#[derive(Deserialize)]
struct GitLabDraftResponse {
    draft: bool,
}
