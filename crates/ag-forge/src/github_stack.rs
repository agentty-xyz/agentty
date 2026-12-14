//! `GitHub` stacked pull requests linked through the `gh stack` extension.
//!
//! Seen on 2026-12-03 with `gh` 2.105 and `gh stack` 0.3: `gh stack link`
//! exits 0 with its answer on stderr and nothing on stdout. Pull requests
//! linked by URL get the first or the second line, and the third, which holds
//! no stack number, when the same ones are linked again; a stack number given
//! first gets one of the last two:
//!
//! ```text
//! Created stack with 2 PRs (stack #54 (https://github.com/<owner>/<repo>/stack/54))
//! Updated stack to 4 PRs (stack #54 (https://github.com/<owner>/<repo>/stack/54))
//! Stack with 4 PRs is already up to date
//! Added 1 PR to stack #54 (...)
//! Stack #54 (...) is already up to date
//! ```
//!
//! Pull request and stack numbers share one sequence, and a stack number that
//! names no stack is read as a pull request, with exit 4 and `failed to look
//! up PR #1: ... Could not resolve to a PullRequest with the number of 1`. One
//! argument exits 1 with `requires at least 2 arg(s), only received 1`.

use std::iter::Peekable;
use std::str::Chars;

use super::GitHubReviewRequestAdapter;
use crate::{
    ForgeCommand, ForgeCommandOutput, ForgeFuture, ForgeKind, ForgeRemote, LinkStackInput,
    ReviewRequestError, ReviewRequestOperations, StackLinkOutcome, StackUnavailable,
    command_output_detail, is_branch_name,
};

/// Exit status `gh stack` gives when stacked pull requests are not enabled
/// for the repository.
const STACKS_UNAVAILABLE_EXIT_CODE: i32 = 9;

/// Warning `gh stack` prints when stacked pull requests are not enabled for
/// the repository.
const STACKS_NOT_ENABLED_MESSAGE: &str = "Stacked PRs are not enabled for this repository";

/// Error `gh` prints when no `stack` command or extension is installed.
const EXTENSION_MISSING_MESSAGE: &str = "unknown command \"stack\"";

/// Texts `gh stack link` puts before the stack number when it reports one:
/// after a created or updated stack, and in an already up-to-date one.
const STACK_NUMBER_PREFIXES: [&str; 2] = ["(stack #", "Stack #"];

/// Fewest pull requests a stack holds.
const MIN_STACK_SIZE: usize = 2;

/// Mark `gh stack` puts before each error line.
const ERROR_LINE_MARK: char = '\u{2717}';

/// Most characters a refusal reason keeps.
const MAX_REASON_CHARS: usize = 200;

impl GitHubReviewRequestAdapter {
    /// Builds the `gh stack link` command for `input`, with every pull
    /// request named by its URL and the repository by `GH_REPO`, so the
    /// command needs no repository around it and pushes no branch.
    ///
    /// # Errors
    /// Returns [`ReviewRequestError::OperationFailed`] when `input` names
    /// fewer than two pull requests, the base is not a valid branch name
    /// (blank, or starting with `-`, for example), or a display id is not
    /// `#` and digits.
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
        if !is_branch_name(&input.base_branch) {
            return Err(Self::link_stack_refusal(format!(
                "invalid stack base branch: `{}`",
                input.base_branch.escape_debug()
            )));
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

        Ok(Self::github_command(remote, arguments)
            .with_environment("GH_REPO", Self::repository(remote)))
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
            StackUnavailable::Refused {
                reason: Self::refusal_reason(&detail),
            }
        };

        StackLinkOutcome::Unavailable(unavailable)
    }

    /// Reduces `gh stack` output to one short line of display text: its first
    /// `✗` error line, or else its last non-empty line, without escape
    /// sequences or control characters, cut to [`MAX_REASON_CHARS`].
    ///
    /// The output carries text the forge chose, so the reason stays
    /// untrusted display text.
    fn refusal_reason(detail: &str) -> String {
        let lines: Vec<String> = detail
            .lines()
            .map(|line| strip_control(line).trim().to_string())
            .filter(|line| !line.is_empty())
            .collect();
        let line = lines
            .iter()
            .find(|line| line.starts_with(ERROR_LINE_MARK))
            .or_else(|| lines.last())
            .map_or("gh stack link failed", String::as_str);

        if line.chars().count() <= MAX_REASON_CHARS {
            return line.to_string();
        }

        let mut reason: String = line.chars().take(MAX_REASON_CHARS - 1).collect();
        reason.push('\u{2026}');

        reason
    }

    /// Reads the stack number from the last `(stack #N` in `text`, or else
    /// the last `Stack #N`.
    fn parse_stack_number(text: &str) -> Option<u64> {
        STACK_NUMBER_PREFIXES.iter().find_map(|prefix| {
            let (_, after_prefix) = text.rsplit_once(prefix)?;
            let digits_end = after_prefix
                .find(|character: char| !character.is_ascii_digit())
                .unwrap_or(after_prefix.len());

            after_prefix[..digits_end].parse().ok()
        })
    }

    /// Builds the error for a stack link refused before any command runs.
    fn link_stack_refusal(message: String) -> ReviewRequestError {
        ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message,
        }
    }
}

/// Removes ANSI escape sequences and every other control character from one
/// line of command output.
fn strip_control(line: &str) -> String {
    let mut text = String::with_capacity(line.len());
    let mut characters = line.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\u{1b}' {
            skip_escape(&mut characters);
        } else if !character.is_control() {
            text.push(character);
        }
    }

    text
}

/// Skips the rest of one escape sequence whose `ESC` was just read.
fn skip_escape(characters: &mut Peekable<Chars<'_>>) {
    match characters.next() {
        // CSI: parameters and intermediates, then one final byte.
        Some('[') => {
            let _ = characters.find(|next| ('@'..='~').contains(next));
        }
        // OSC, such as a hyperlink.
        Some(']') => skip_operating_system_command(characters),
        // A two-character escape, such as saving the cursor, or the end.
        _ => {}
    }
}

/// Skips an operating system command up to `BEL` or the string terminator
/// `ESC \`.
fn skip_operating_system_command(characters: &mut Peekable<Chars<'_>>) {
    while let Some(next) = characters.next() {
        if next == '\u{7}' || (next == '\u{1b}' && characters.next_if_eq(&'\\').is_some()) {
            return;
        }
    }
}
