//! `GitHub` stacked pull requests linked through the `gh stack` extension.

use super::GitHubReviewRequestAdapter;
use crate::{
    ForgeCommand, ForgeCommandOutput, ForgeFuture, ForgeKind, ForgeRemote, LinkStackInput,
    ReviewRequestError, ReviewRequestOperations, StackLinkOutcome, StackUnavailable,
    command_output_detail,
};

/// Exit status `gh stack` gives when stacked pull requests are not enabled
/// for the repository.
const STACKS_UNAVAILABLE_EXIT_CODE: i32 = 9;

/// Warning `gh stack` prints when stacked pull requests are not enabled for
/// the repository.
const STACKS_NOT_ENABLED_MESSAGE: &str = "Stacked PRs are not enabled for this repository";

/// Error `gh` prints when no `stack` command or extension is installed.
const EXTENSION_MISSING_MESSAGE: &str = "unknown command \"stack\"";

/// Text `gh stack link` puts before the stack number when it reports one.
const STACK_NUMBER_PREFIX: &str = "(stack #";

/// Fewest pull requests a stack holds.
const MIN_STACK_SIZE: usize = 2;

impl GitHubReviewRequestAdapter {
    /// Builds the `gh stack link` command for `input`, run in the remote's
    /// worktree with every pull request named by its URL.
    ///
    /// # Errors
    /// Returns [`ReviewRequestError::OperationFailed`] when `input` names
    /// fewer than two pull requests, a display id is not `#` and digits, or
    /// `remote` has no worktree to run in.
    pub(crate) fn link_stack_command(
        remote: &ForgeRemote,
        input: &LinkStackInput,
    ) -> Result<ForgeCommand, ReviewRequestError> {
        if input.display_ids.len() < MIN_STACK_SIZE {
            return Err(Self::link_stack_refusal(format!(
                "a stack needs at least {MIN_STACK_SIZE} pull requests, got {}",
                input.display_ids.len()
            )));
        }
        if remote.command_working_directory.is_none() {
            return Err(Self::link_stack_refusal(
                "linking a stack needs the repository worktree".to_string(),
            ));
        }

        let mut arguments = vec![
            "stack".to_string(),
            "link".to_string(),
            "--base".to_string(),
            input.base_branch.clone(),
        ];
        for display_id in &input.display_ids {
            let number = Self::parse_display_id(display_id)?;
            arguments.push(format!("{}/pull/{number}", remote.web_url));
        }

        Ok(Self::github_command(remote, arguments).with_environment(
            "GH_REPO",
            format!("{}/{}/{}", remote.host, remote.namespace, remote.project),
        ))
    }

    /// Runs one `gh stack link` command after authentication; every outcome
    /// of the command itself, including a failure to start it, is an
    /// [`StackLinkOutcome`], so linking never fails a publish.
    pub(crate) fn link_authenticated_stack(
        &self,
        remote: ForgeRemote,
        command: ForgeCommand,
    ) -> ForgeFuture<Result<StackLinkOutcome, ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            let outcome = match operations.run_command(&remote, command).await {
                Ok(output) => Self::parse_stack_link_output(&output),
                Err(error) => StackLinkOutcome::Unavailable(StackUnavailable::Refused {
                    reason: ReviewRequestOperations::map_spawn_error(&remote, error)
                        .detail_message(),
                }),
            };

            Ok(outcome)
        })
    }

    /// Tells a linked stack from each reason `gh stack link` gives for not
    /// linking one.
    fn parse_stack_link_output(output: &ForgeCommandOutput) -> StackLinkOutcome {
        if output.success() {
            return StackLinkOutcome::Linked {
                stack_number: Self::parse_stack_number(&output.stderr)
                    .or_else(|| Self::parse_stack_number(&output.stdout)),
            };
        }

        let detail = command_output_detail(output);
        let unavailable = if output.exit_code == Some(STACKS_UNAVAILABLE_EXIT_CODE)
            || detail.contains(STACKS_NOT_ENABLED_MESSAGE)
        {
            StackUnavailable::NotEnabled
        } else if detail.contains(EXTENSION_MISSING_MESSAGE) {
            StackUnavailable::ExtensionMissing
        } else {
            StackUnavailable::Refused { reason: detail }
        };

        StackLinkOutcome::Unavailable(unavailable)
    }

    /// Reads the stack number from the last `(stack #N` in `text`.
    fn parse_stack_number(text: &str) -> Option<u64> {
        let (_, after_prefix) = text.rsplit_once(STACK_NUMBER_PREFIX)?;
        let digits_end = after_prefix
            .find(|character: char| !character.is_ascii_digit())
            .unwrap_or(after_prefix.len());

        after_prefix[..digits_end].parse().ok()
    }

    /// Builds the error for a stack link refused before any command runs.
    fn link_stack_refusal(message: String) -> ReviewRequestError {
        ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message,
        }
    }
}
