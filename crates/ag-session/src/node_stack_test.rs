//! Stacks follow chains of open pull requests in graph order: one chain per
//! line, the first dependent of a fork, nothing for a single member, and a
//! new chain above a member that cannot be linked.

use super::{NodeStack, StackMember, node_stacks};
use crate::TaskWorktreeId;

/// Where a member's pull request stands in a table row.
#[derive(Clone, Copy)]
enum Pr {
    /// Open, with a display identifier.
    Open,
    /// Merged or closed.
    Gone,
    /// Open on the forge, but without a display identifier yet.
    Unnamed,
}

/// The worktree `id` of session `s`.
fn worktree(id: &str) -> TaskWorktreeId {
    TaskWorktreeId {
        session_id: "s".into(),
        worktree_id: id.into(),
    }
}

/// Member `id` based on worktree `base`, with its pull request in `pr`.
fn member(id: &str, base: Option<&str>, pr: Pr) -> StackMember {
    StackMember {
        base: base.map(worktree),
        display_id: (!matches!(pr, Pr::Unnamed)).then(|| format!("#{id}")),
        is_open: !matches!(pr, Pr::Gone),
        worktree: worktree(id),
    }
}

/// The stack of worktrees `ids`, bottom to top.
fn stack(ids: &[&str]) -> NodeStack {
    NodeStack {
        members: ids.iter().map(|id| worktree(id)).collect(),
    }
}

#[test]
fn stacks_follow_the_graph_shape() {
    // Arrange
    let cases: Vec<(&str, Vec<StackMember>, Vec<NodeStack>)> = vec![
        (
            "a line of three",
            vec![
                member("a", None, Pr::Open),
                member("b", Some("a"), Pr::Open),
                member("c", Some("b"), Pr::Open),
            ],
            vec![stack(&["a", "b", "c"])],
        ),
        (
            "a fork keeps its first dependent and leaves the second out",
            vec![
                member("a", None, Pr::Open),
                member("b", Some("a"), Pr::Open),
                member("c", Some("a"), Pr::Open),
                member("d", Some("c"), Pr::Open),
            ],
            vec![stack(&["a", "b"])],
        ),
        (
            "two separate lines",
            vec![
                member("a", None, Pr::Open),
                member("c", None, Pr::Open),
                member("b", Some("a"), Pr::Open),
                member("d", Some("c"), Pr::Open),
            ],
            vec![stack(&["a", "b"]), stack(&["c", "d"])],
        ),
        (
            "a merged bottom leaves the line above it",
            vec![
                member("a", None, Pr::Gone),
                member("b", Some("a"), Pr::Open),
                member("c", Some("b"), Pr::Open),
            ],
            vec![stack(&["b", "c"])],
        ),
        (
            "a closed middle ends the chain below it",
            vec![
                member("a", None, Pr::Open),
                member("b", Some("a"), Pr::Gone),
                member("c", Some("b"), Pr::Open),
                member("d", Some("c"), Pr::Open),
            ],
            vec![stack(&["c", "d"])],
        ),
        (
            "a member without a display identifier ends the chain",
            vec![
                member("a", None, Pr::Open),
                member("b", Some("a"), Pr::Unnamed),
                member("c", Some("b"), Pr::Open),
            ],
            Vec::new(),
        ),
        (
            "an unnamed middle starts a new chain above it",
            vec![
                member("a", None, Pr::Open),
                member("b", Some("a"), Pr::Unnamed),
                member("c", Some("b"), Pr::Open),
                member("d", Some("c"), Pr::Open),
            ],
            vec![stack(&["c", "d"])],
        ),
        (
            "a single node",
            vec![member("a", None, Pr::Open)],
            Vec::new(),
        ),
        (
            "a base outside the members starts a chain",
            vec![
                member("b", Some("x"), Pr::Open),
                member("c", Some("b"), Pr::Open),
            ],
            vec![stack(&["b", "c"])],
        ),
        (
            "a dependent listed before its base",
            vec![
                member("c", Some("b"), Pr::Open),
                member("d", Some("a"), Pr::Open),
                member("a", None, Pr::Open),
                member("b", Some("a"), Pr::Open),
            ],
            vec![stack(&["a", "d"])],
        ),
    ];

    for (name, members, expected) in cases {
        // Act
        let stacks = node_stacks(&members);

        // Assert
        assert_eq!(stacks, expected, "{name}");
    }
}

#[test]
fn malformed_members_give_no_stack() {
    // Arrange
    let cases: Vec<(&str, Vec<StackMember>)> = vec![
        (
            "a two-member cycle",
            vec![
                member("a", Some("b"), Pr::Open),
                member("b", Some("a"), Pr::Open),
            ],
        ),
        (
            "a member based on itself",
            vec![member("a", Some("a"), Pr::Open)],
        ),
        (
            "a repeated worktree counts once",
            vec![
                member("a", None, Pr::Open),
                member("a", Some("a"), Pr::Open),
            ],
        ),
        ("no members", Vec::new()),
    ];

    for (name, members) in cases {
        // Act
        let stacks = node_stacks(&members);

        // Assert
        assert_eq!(stacks, Vec::new(), "{name}");
    }
}
