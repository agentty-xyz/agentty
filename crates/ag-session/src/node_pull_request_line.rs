//! What one node's pull request shows in a view: a pure projection of its
//! stored record, in the host's words.

use crate::{ForgeKind, NodePullRequest, NodePullRequestState};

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
    /// Forge stack it is linked into, if any.
    pub stack_number: Option<u64>,
    /// Where the pull request stands.
    pub state: NodePullRequestState,
    /// The line's account in the host's words, such as `PR #12 draft`,
    /// `MR !12 merged`, or `pushed, no pull request yet`, followed by what
    /// the host last read of an open one and the problem that holds it, if
    /// any.
    pub text: String,
    /// Address of the pull request as the host stored it, to be checked
    /// against the remote before it is opened.
    pub url: Option<String>,
}

impl NodePullRequestLine {
    /// The line of the pull request `record` holds.
    #[must_use]
    pub fn of(record: &NodePullRequest) -> Self {
        let name = |forge: ForgeKind| forge.review_request_short_name();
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

                format!("{} {display_id}{outcome}", name(forge))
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
            text.push_str(summary);
        }
        if let Some(problem) = &record.problem {
            text.push_str(" · problem: ");
            text.push_str(problem);
        }

        Self {
            base: record.base_branch.clone(),
            display_id: record.display_id.clone(),
            forge: record.forge_kind,
            is_draft: record.is_draft,
            problem: record.problem.clone(),
            stack_number: record.stack_number,
            state: record.state,
            text,
            url: record.web_url.clone(),
        }
    }
}

#[cfg(test)]
#[path = "node_pull_request_line_test.rs"]
mod tests;
