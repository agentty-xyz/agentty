//! Which node pull requests go into one stack, read from the graph's shape:
//! each chain of open pull requests whose bases are one another's branches.

use std::collections::HashMap;

use crate::TaskWorktreeId;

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
