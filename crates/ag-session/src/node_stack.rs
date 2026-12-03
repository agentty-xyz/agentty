//! Which node pull requests go into one stack, read from the graph's shape:
//! each chain of open pull requests whose bases are one another's branches,
//! where each pull request stands against those stacks, and what the host
//! says when the forge does not link one.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;

use ag_forge::StackUnavailable;

use crate::{ExecutionGraph, ForgeKind, NodePullRequest, NodePullRequestState, TaskWorktreeId};

/// The follow-up ledger key of a pull request that was offered to a stack
/// link the forge made without a stack number, or did not make, so the host
/// does not offer the same chain again until it gains a member.
pub const STACK_LINK_KEY: &str = "stack-link";

/// What every key [`stack_unavailable_key`] makes starts with.
pub const STACK_UNAVAILABLE_KEY_PREFIX: &str = "stack-unavailable:";

/// One node worktree whose pull request may join a stack.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StackMember {
    /// The node worktree the member's branch was created from, when that
    /// base is another node's worktree; `None` when it is a branch of the
    /// repository.
    pub base: Option<TaskWorktreeId>,
    /// The forge's display identifier of the member's pull request, such as
    /// `#7`, once it has one.
    pub display_id: Option<String>,
    /// Whether the member's pull request is open on the forge.
    pub is_open: bool,
    /// The member's own worktree.
    pub worktree: TaskWorktreeId,
}

impl StackMember {
    /// The member the pull request `record` stands for: its base is the
    /// worktree it was opened on, and it is open while the record is.
    #[must_use]
    pub fn of(record: &NodePullRequest) -> Self {
        Self {
            base: record.base_worktree.clone(),
            display_id: record.display_id.clone(),
            is_open: record.state == NodePullRequestState::Open,
            worktree: record.worktree.clone(),
        }
    }

    /// Whether the member's pull request can be linked: it is open and the
    /// forge gave it an identifier.
    fn is_linkable(&self) -> bool {
        self.is_open && self.display_id.is_some()
    }
}

/// One chain of node pull requests to link into a stack.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodeStack {
    /// The chain's worktrees from bottom to top, at least two; each one's
    /// base is the worktree before it.
    pub members: Vec<TaskWorktreeId>,
}

/// Groups the node pull requests in `members_in_graph_order` into stacks.
///
/// The members come in the order their graph lists them. Only the first entry
/// of a worktree is a member; a later entry of the same worktree is ignored.
///
/// A chain starts at a member whose pull request can be linked (open, with a
/// display identifier) and whose base is not such a member: no base, a base
/// outside the members, or a member whose pull request merged, closed, or has
/// no identifier yet. From there it follows, at each step, the first linkable
/// dependent in graph order. Another dependent of the same base starts no
/// chain and keeps the base set when its pull request opened. A member that
/// cannot be linked ends the chain, the member above it starts a new one, and
/// a chain of one is dropped.
///
/// The stacks come in the graph order of their bottom members, and the same
/// members always give the same stacks, so linking a chain again is the same
/// call.
pub fn node_stacks(members_in_graph_order: &[StackMember]) -> Vec<NodeStack> {
    let positions = first_positions(members_in_graph_order);
    let has_linkable_base = |member: &StackMember| {
        member
            .base
            .as_ref()
            .and_then(|base| positions.get(base))
            .is_some_and(|&index| members_in_graph_order[index].is_linkable())
    };

    members_in_graph_order
        .iter()
        .enumerate()
        .filter(|(index, member)| {
            positions[&member.worktree] == *index
                && member.is_linkable()
                && !has_linkable_base(member)
        })
        .filter_map(|(bottom, _)| {
            let chain = chain_from(members_in_graph_order, &positions, bottom);
            (chain.len() >= 2).then(|| NodeStack {
                members: chain
                    .into_iter()
                    .map(|index| members_in_graph_order[index].worktree.clone())
                    .collect(),
            })
        })
        .collect()
}

/// The records of `graph`'s node pull requests among `records`, in the order
/// `graph` lists their nodes: the order [`node_stacks`] reads. A record of
/// another graph, or of a node this revision does not hold, is left out.
#[must_use]
pub fn records_in_graph_order<'records>(
    graph: &ExecutionGraph,
    records: &'records [NodePullRequest],
) -> Vec<&'records NodePullRequest> {
    graph
        .nodes
        .iter()
        .filter_map(|node| {
            records
                .iter()
                .find(|record| record.graph_id == graph.id && record.node_id == node.id)
        })
        .collect()
}

/// Where one node pull request stands against the stacks of its graph.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NodeStackPlace {
    /// It targets a branch of the repository and heads no linked stack, so
    /// there is nothing to say.
    #[default]
    Alone,
    /// The forge linked it into this stack.
    Stack(u64),
    /// The forge linked it into a stack without naming its number.
    Unnumbered,
    /// It is open and targets another node's branch, which the host set when
    /// it opened it, and no stack links them.
    HandSet,
    /// It is open and targets an open node's branch, but no stack holds it:
    /// a GitHub stack is one line, so a second dependent of a node, and what
    /// builds on that dependent, stay out.
    LeftOut,
    /// It targets another node's branch on a forge without stacks.
    NoStacks,
}

impl NodeStackPlace {
    /// The host's wording of the place, none for [`NodeStackPlace::Alone`].
    #[must_use]
    pub fn wording(self) -> Option<String> {
        let fixed = match self {
            Self::Alone => return None,
            Self::Stack(number) => return Some(format!("stack {number}")),
            Self::Unnumbered => "in a stack",
            Self::HandSet => "base set by hand",
            Self::LeftOut => "not in a stack: GitHub stacks are a line",
            Self::NoStacks => {
                "GitLab has no stacks; the merge request targets the branch it builds on"
            }
        };

        Some(fixed.to_string())
    }
}

/// The place of each of `records_in_graph_order`, one graph's records in
/// the order [`records_in_graph_order`] gives, by worktree.
///
/// A stored stack number is the stack. A record on a forge without stacks
/// that targets another node's branch has none. An open record in a chain
/// of [`node_stacks`] that `linked_unnumbered` names, the worktrees whose
/// last offered link the forge made without a number, is in a stack. Any
/// other open record that targets another node's branch was set by hand,
/// unless both it and that branch's pull request could be linked and no
/// chain holds it: then a line left it out. A record that is not open and
/// has no stack number has nothing to say.
#[must_use]
pub fn node_stack_places<S: BuildHasher>(
    records_in_graph_order: &[&NodePullRequest],
    linked_unnumbered: &HashSet<TaskWorktreeId, S>,
) -> HashMap<TaskWorktreeId, NodeStackPlace> {
    let members = records_in_graph_order
        .iter()
        .map(|record| StackMember::of(record))
        .collect::<Vec<_>>();
    let stacked = node_stacks(&members)
        .into_iter()
        .flat_map(|stack| stack.members)
        .collect::<HashSet<_>>();
    let linkable = members
        .iter()
        .filter(|member| member.is_linkable())
        .map(|member| &member.worktree)
        .collect::<HashSet<_>>();

    records_in_graph_order
        .iter()
        .map(|record| {
            let is_open = record.state == NodePullRequestState::Open;
            let in_stack = stacked.contains(&record.worktree);
            let place = match (&record.base_worktree, record.stack_number) {
                (Some(_), _) if record.forge_kind == Some(ForgeKind::GitLab) => {
                    NodeStackPlace::NoStacks
                }
                (_, Some(number)) => NodeStackPlace::Stack(number),
                _ if is_open && in_stack && linked_unnumbered.contains(&record.worktree) => {
                    NodeStackPlace::Unnumbered
                }
                (None, None) => NodeStackPlace::Alone,
                (Some(_), None) if !is_open => NodeStackPlace::Alone,
                (Some(base), None)
                    if !in_stack
                        && linkable.contains(&record.worktree)
                        && linkable.contains(base) =>
                {
                    NodeStackPlace::LeftOut
                }
                (Some(_), None) => NodeStackPlace::HandSet,
            };

            (record.worktree.clone(), place)
        })
        .collect()
}

/// The follow-up ledger key that records the chat was told the forge could
/// not link a stack for `reason`, so it is told once per session and kind of
/// reason.
#[must_use]
pub fn stack_unavailable_key(reason: &StackUnavailable) -> String {
    let kind = match reason {
        StackUnavailable::ExtensionMissing => "extension-missing",
        StackUnavailable::NotEnabled => "not-enabled",
        StackUnavailable::ForgeNotSupported => "forge-not-supported",
        StackUnavailable::Refused { .. } => "refused",
    };

    format!("{STACK_UNAVAILABLE_KEY_PREFIX}{kind}")
}

/// What the chat says once the forge did not link the pull requests at
/// `urls`, bottom to top on `base_branch`, for `reason`: that their bases
/// stay as the host set them, and the command that links them by hand. The
/// command names pull requests by address only, never by a bare number,
/// which the extension could read as a stack number, and is left out when
/// the branch or an address holds a character a shell or the code span
/// could read as more than text.
#[must_use]
pub fn stack_unavailable_notice(
    reason: &StackUnavailable,
    base_branch: &str,
    urls: &[&str],
) -> String {
    let reason = match reason {
        StackUnavailable::ExtensionMissing => {
            "the `gh stack` extension is not installed".to_string()
        }
        StackUnavailable::NotEnabled => "stacks are not enabled for this repository".to_string(),
        StackUnavailable::ForgeNotSupported => "this forge has no stacks".to_string(),
        // The forge's own words are untrusted display text: they keep no
        // backtick that could close the host's code span early.
        StackUnavailable::Refused { reason } => {
            format!("`gh stack link` refused: {}", reason.replace('`', "'"))
        }
    };

    let notice = format!(
        "Could not link the pull requests into a GitHub stack ({reason}). Their bases are set by \
         hand."
    );
    if !is_plain_argument(base_branch) || !urls.iter().all(|url| is_plain_argument(url)) {
        return notice;
    }

    format!(
        "{notice} To link them yourself: `gh stack link --base {base_branch} {}`.",
        urls.join(" ")
    )
}

/// Whether `argument` is safe to paste into a shell command unquoted:
/// nonempty, not an option, and made only of ASCII letters, digits, and
/// `.`, `_`, `/`, `:`, and `-`.
fn is_plain_argument(argument: &str) -> bool {
    !argument.is_empty()
        && !argument.starts_with('-')
        && argument.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '/' | ':' | '-')
        })
}

/// The position of each worktree's first entry in `members_in_graph_order`.
fn first_positions(members_in_graph_order: &[StackMember]) -> HashMap<&TaskWorktreeId, usize> {
    let mut positions = HashMap::new();
    for (index, member) in members_in_graph_order.iter().enumerate() {
        positions.entry(&member.worktree).or_insert(index);
    }

    positions
}

/// The positions of the chain that starts at `bottom`, following the first
/// linkable dependent in graph order among the first entries of each worktree.
///
/// No position repeats: the bottom's base is not a linkable member, and every
/// other member's one base is the member before it.
fn chain_from(
    members_in_graph_order: &[StackMember],
    positions: &HashMap<&TaskWorktreeId, usize>,
    bottom: usize,
) -> Vec<usize> {
    let mut chain = vec![bottom];
    let mut top = bottom;
    while let Some(next) = (0..members_in_graph_order.len()).find(|index| {
        let member = &members_in_graph_order[*index];

        positions[&member.worktree] == *index
            && member.is_linkable()
            && member.base.as_ref() == Some(&members_in_graph_order[top].worktree)
    }) {
        chain.push(next);
        top = next;
    }

    chain
}

#[cfg(test)]
#[path = "node_stack_test.rs"]
mod tests;
