//! What one node's pull request shows in a view: a pure projection of its
//! stored record and its place among its graph's stacks, in the host's
//! words.

use crate::{ForgeKind, NodePullRequest, NodePullRequestState, NodeStackPlace};

/// One node's pull request as a view shows it: the identity and state the
/// forge gave it, the host's account of it in `text`, and the address the
/// host stored for it.
///
/// A record exists once the host decided to publish the node's worktree, so
/// a worktree that still waits for the user's decision has no line. Every
/// value comes from the record, never from the forge's own words: the title
/// the forge shows is not part of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodePullRequestLine {
    /// Branch the pull request asks to merge into.
    pub base: String,
    /// The forge's identity of the pull request, such as `#12` on GitHub
    /// or `!12` on GitLab, once it has one.
    pub display_id: Option<String>,
    /// Forge that hosts it, once it has a pull request.
    pub forge: Option<ForgeKind>,
    /// Whether the forge last showed it as a draft.
    pub is_draft: bool,
    /// The host's reason publishing is stuck, if it is.
    pub problem: Option<String>,
    /// Where it stands against its graph's stacks.
    pub stack: NodeStackPlace,
    /// Where the pull request stands.
    pub state: NodePullRequestState,
    /// The line's account in the host's words, such as `PR #12 draft`,
    /// `MR !12 merged`, or `pushed, no pull request yet`, followed by what
    /// the host last read of an open one, its stack on a forge with stacks,
    /// and the problem that holds it, if any.
    pub text: String,
    /// Address of the pull request as the host stored it, to be checked
    /// against the remote before it is opened.
    pub url: Option<String>,
}

impl NodePullRequestLine {
    /// The line of the pull request `record` holds, in `stack` among its
    /// graph's stacks, as [`crate::node_stack_places`] finds it.
    #[must_use]
    pub fn of(record: &NodePullRequest, stack: NodeStackPlace) -> Self {
        let mut text = match (record.state, &record.display_id, record.forge_kind) {
            (NodePullRequestState::Publishing, ..) => "publishing".to_string(),
            (NodePullRequestState::Pushed, ..) => "pushed, no pull request yet".to_string(),
            (state, Some(display_id), Some(forge)) => {
                let outcome = match state {
                    NodePullRequestState::Merged => " merged",
                    NodePullRequestState::Closed => " closed",
                    _ if record.is_draft => " draft",
                    _ => "",
                };

                format!(
                    "{} {}{outcome}",
                    forge.review_request_short_name(),
                    one_line(display_id)
                )
            }
            // A found pull request always stores its identity and forge
            // together, so a bare open, merged, or closed record is one
            // the host could not have written.
            (state, ..) => format!("{state:?}").to_lowercase(),
        };
        if record.state == NodePullRequestState::Open
            && let Some(summary) = &record.status_summary
        {
            text.push_str(" · ");
            text.push_str(&one_line(summary));
        }
        // A forge without stacks says so only in the details, which name
        // the branch the request targets.
        if stack != NodeStackPlace::NoStacks
            && let Some(wording) = stack.wording()
        {
            text.push_str(" · ");
            text.push_str(&wording);
        }
        if let Some(problem) = &record.problem {
            text.push_str(" · problem: ");
            text.push_str(&one_line(problem));
        }

        Self {
            base: one_line(&record.base_branch),
            display_id: record.display_id.clone(),
            forge: record.forge_kind,
            is_draft: record.is_draft,
            problem: record.problem.as_deref().map(one_line),
            stack,
            state: record.state,
            text,
            url: record.web_url.clone(),
        }
    }
}

/// `text` on one line, its control characters and runs of whitespace
/// collapsed to single spaces, so a stored value never adds a row to a view.
fn one_line(text: &str) -> String {
    text.split(|character: char| character.is_control() || character.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
#[path = "node_pull_request_line_test.rs"]
mod tests;
