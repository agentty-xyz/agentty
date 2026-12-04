//! What one node's pull request shows in a view: a pure projection of its
//! stored record and its place among its graph's stacks, in the host's
//! words.

use crate::{ForgeKind, NodePullRequest, NodePullRequestState, NodeStackPlace};

/// Pull requests a clause names one by one before it counts the rest.
const LISTED_DISPLAY_IDS: usize = 5;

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
            // A merged record has nothing left to publish; what it holds is
            // why the host kept the node's worktree.
            text.push_str(if record.state == NodePullRequestState::Merged {
                " · worktree kept: "
            } else {
                " · problem: "
            });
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

    /// The sentence a confirmation adds when removing worktrees, nodes, or
    /// sessions leaves the open pull requests of `lines` where they are,
    /// with the branches pushed for them, or an empty string when no line
    /// is an open pull request. Removing never touches a record, the forge,
    /// or the remote, so the sentence is the same whatever is removed.
    ///
    /// It names each pull request as its forge does, such as `pull request
    /// #12` on GitHub and `merge request !4` on GitLab, and calls a draft a
    /// draft. A line without the identity of its pull request is not named.
    #[must_use]
    pub fn stay_open_clause<'a>(lines: impl IntoIterator<Item = &'a Self>) -> String {
        // Groups of one forge and draft state, in the order first seen.
        let mut groups: Vec<(ForgeKind, bool, Vec<String>)> = Vec::new();
        for line in lines {
            let (NodePullRequestState::Open, Some(forge), Some(display_id)) =
                (line.state, line.forge, &line.display_id)
            else {
                continue;
            };
            let display_id = one_line(display_id);
            match groups.iter_mut().find(|(group_forge, is_draft, _)| {
                *group_forge == forge && *is_draft == line.is_draft
            }) {
                Some((_, _, display_ids)) => display_ids.push(display_id),
                None => groups.push((forge, line.is_draft, vec![display_id])),
            }
        }
        let count: usize = groups
            .iter()
            .map(|(_, _, display_ids)| display_ids.len())
            .sum();
        if count == 0 {
            return String::new();
        }
        let named = groups
            .iter()
            .map(|(forge, is_draft, display_ids)| {
                format!(
                    "{}{}{} {}",
                    if *is_draft { "draft " } else { "" },
                    forge.review_request_name(),
                    if display_ids.len() == 1 { "" } else { "s" },
                    list_display_ids(display_ids),
                )
            })
            .collect::<Vec<_>>();
        let named = join_in_prose(&named, "the ");
        let (verb, branches) = if count == 1 {
            ("stays", "its remote branch is")
        } else {
            ("stay", "their remote branches are")
        };

        format!("The {named} {verb} open and {branches} not deleted.")
    }
}

/// Identities listed in prose, such as `#1, #2 and #3`, at most
/// [`LISTED_DISPLAY_IDS`] of them before the rest are counted.
fn list_display_ids(display_ids: &[String]) -> String {
    let (listed, hidden) = display_ids.split_at(display_ids.len().min(LISTED_DISPLAY_IDS));
    if hidden.is_empty() {
        join_in_prose(listed, "")
    } else {
        format!("{} and {} more", listed.join(", "), hidden.len())
    }
}

/// `items` as prose, each led by `article`: `a, b and c`.
fn join_in_prose(items: &[String], article: &str) -> String {
    let separator = format!(", {article}");
    let joined = items.join(&separator);

    match joined.rsplit_once(&separator) {
        Some((first, last)) => format!("{first} and {article}{last}"),
        None => joined,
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
