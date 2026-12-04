//! A node's pull request line words every stored state in the host's own
//! terms, per forge, and carries the stored address and stack unchanged.

use super::NodePullRequestLine;
use crate::{ForgeKind, NodePullRequest, NodePullRequestState, NodeStackPlace, TaskWorktreeId};

/// A record in `state`, with the pull request `display_id` of `forge` when
/// both are given.
fn record(
    state: NodePullRequestState,
    found: Option<(&str, ForgeKind)>,
    is_draft: bool,
) -> NodePullRequest {
    NodePullRequest {
        worktree: TaskWorktreeId {
            session_id: "s".into(),
            worktree_id: "w".into(),
        },
        generation: 1,
        graph_id: "g".into(),
        node_id: "api".into(),
        state,
        problem: None,
        remote_name: "origin".into(),
        head_branch: "wt/s-w".into(),
        base_branch: "main".into(),
        base_worktree: None,
        intended_commit: None,
        pushed_commit: None,
        display_id: found.map(|(display_id, _)| display_id.to_string()),
        forge_kind: found.map(|(_, forge)| forge),
        web_url: found.map(|(display_id, _)| format!("https://forge.test/{display_id}")),
        title: None,
        status_summary: None,
        is_draft,
        stack_number: None,
        last_refreshed_at: None,
        created_at: 1,
        updated_at: 1,
    }
}

#[test]
fn each_state_is_worded_per_forge() {
    // Arrange
    let github = Some(("#12", ForgeKind::GitHub));
    let gitlab = Some(("!12", ForgeKind::GitLab));
    let cases = [
        (NodePullRequestState::Publishing, None, true, "publishing"),
        (
            NodePullRequestState::Pushed,
            None,
            true,
            "pushed, no pull request yet",
        ),
        (NodePullRequestState::Open, github, true, "PR #12 draft"),
        (NodePullRequestState::Open, github, false, "PR #12"),
        (NodePullRequestState::Open, gitlab, true, "MR !12 draft"),
        (NodePullRequestState::Open, gitlab, false, "MR !12"),
        (NodePullRequestState::Merged, github, true, "PR #12 merged"),
        (NodePullRequestState::Merged, gitlab, false, "MR !12 merged"),
        (NodePullRequestState::Closed, github, false, "PR #12 closed"),
        (NodePullRequestState::Closed, gitlab, true, "MR !12 closed"),
        (NodePullRequestState::Open, None, false, "open"),
    ];

    for (state, found, is_draft, expected) in cases {
        // Act
        let line = NodePullRequestLine::of(&record(state, found, is_draft), NodeStackPlace::Alone);

        // Assert
        assert_eq!(line.text, expected, "{state:?} {found:?} {is_draft}");
        assert_eq!(line.state, state);
        assert_eq!(line.forge, found.map(|(_, forge)| forge));
        assert_eq!(line.display_id.as_deref(), found.map(|(id, _)| id));
        assert_eq!(line.is_draft, is_draft);
    }
}

#[test]
fn the_line_carries_the_stored_base_address_and_stack() {
    // Arrange
    let mut stored = record(
        NodePullRequestState::Open,
        Some(("#7", ForgeKind::GitHub)),
        true,
    );
    stored.base_branch = "wt/s-base".into();

    // Act
    let line = NodePullRequestLine::of(&stored, NodeStackPlace::Stack(3));

    // Assert
    assert_eq!(line.base, "wt/s-base");
    assert_eq!(line.url.as_deref(), Some("https://forge.test/#7"));
    assert_eq!(line.stack, NodeStackPlace::Stack(3));
    assert_eq!(line.problem, None);
}

#[test]
fn the_row_says_the_stack_place_on_a_forge_with_stacks() {
    // Arrange
    let github = Some(("#7", ForgeKind::GitHub));
    let gitlab = Some(("!7", ForgeKind::GitLab));
    let cases = [
        (github, NodeStackPlace::Alone, "PR #7"),
        (github, NodeStackPlace::Stack(3), "PR #7 · stack 3"),
        (github, NodeStackPlace::HandSet, "PR #7 · base set by hand"),
        (
            github,
            NodeStackPlace::LeftOut,
            "PR #7 · not in a stack: GitHub stacks are a line",
        ),
        (gitlab, NodeStackPlace::NoStacks, "MR !7"),
    ];

    for (found, place, expected) in cases {
        let mut stored = record(NodePullRequestState::Open, found, false);
        stored.problem = Some("stuck".into());

        // Act
        let line = NodePullRequestLine::of(&stored, place);

        // Assert
        assert_eq!(
            line.text,
            format!("{expected} · problem: stuck"),
            "{place:?}"
        );
    }
}

#[test]
fn what_the_host_read_follows_only_an_open_pull_request() {
    // Arrange
    let found = Some(("#12", ForgeKind::GitHub));
    let mut open = record(NodePullRequestState::Open, found, true);
    open.status_summary = Some("2 checks failed".into());
    let mut merged = record(NodePullRequestState::Merged, found, false);
    merged.status_summary = Some("checks running".into());

    // Act
    let open = NodePullRequestLine::of(&open, NodeStackPlace::Alone);
    let merged = NodePullRequestLine::of(&merged, NodeStackPlace::Alone);

    // Assert
    assert_eq!(open.text, "PR #12 draft · 2 checks failed");
    assert_eq!(merged.text, "PR #12 merged");
}

#[test]
fn a_stuck_publish_says_its_problem_in_every_state() {
    // Arrange
    let found = Some(("!4", ForgeKind::GitLab));
    let problem = "Sign in to the forge's command line first";
    let cases = [
        (NodePullRequestState::Publishing, None, "publishing"),
        (
            NodePullRequestState::Pushed,
            None,
            "pushed, no pull request yet",
        ),
        (NodePullRequestState::Open, found, "MR !4 draft"),
    ];

    for (state, found, expected) in cases {
        let mut stuck = record(state, found, true);
        stuck.problem = Some(problem.into());

        // Act
        let line = NodePullRequestLine::of(&stuck, NodeStackPlace::Alone);

        // Assert
        assert_eq!(line.text, format!("{expected} · problem: {problem}"));
        assert_eq!(line.problem.as_deref(), Some(problem));
    }
}

#[test]
fn a_merged_record_says_why_its_worktree_was_kept() {
    // Arrange
    let mut merged = record(
        NodePullRequestState::Merged,
        Some(("#12", ForgeKind::GitHub)),
        false,
    );
    merged.problem = Some("its folder holds changes not committed".into());

    // Act
    let line = NodePullRequestLine::of(&merged, NodeStackPlace::Alone);

    // Assert
    assert_eq!(
        line.text,
        "PR #12 merged · worktree kept: its folder holds changes not committed"
    );
}

#[test]
fn stored_text_never_adds_a_row_to_a_view() {
    // Arrange
    let mut stored = record(
        NodePullRequestState::Open,
        Some(("#12\n", ForgeKind::GitHub)),
        true,
    );
    stored.status_summary = Some("2 checks\nfailed\x1b[0m".into());
    stored.problem = Some("Sign in\r\n  first".into());
    stored.base_branch = "ma\nin".into();

    // Act
    let line = NodePullRequestLine::of(&stored, NodeStackPlace::Alone);

    // Assert
    assert_eq!(
        line.text,
        "PR #12 draft · 2 checks failed [0m · problem: Sign in first"
    );
    assert_eq!(line.problem.as_deref(), Some("Sign in first"));
    assert_eq!(line.base, "ma in");
}

/// The line of an open pull request `display_id` on `forge`.
fn open_line(display_id: &str, forge: ForgeKind, is_draft: bool) -> NodePullRequestLine {
    NodePullRequestLine::of(
        &record(
            NodePullRequestState::Open,
            Some((display_id, forge)),
            is_draft,
        ),
        NodeStackPlace::Alone,
    )
}

#[test]
fn no_open_pull_request_adds_no_clause() {
    // Arrange
    let found = Some(("#12", ForgeKind::GitHub));
    let lines = [
        NodePullRequestState::Publishing,
        NodePullRequestState::Pushed,
        NodePullRequestState::Merged,
        NodePullRequestState::Closed,
    ]
    .map(|state| NodePullRequestLine::of(&record(state, found, true), NodeStackPlace::Alone));
    let identityless = NodePullRequestLine::of(
        &record(NodePullRequestState::Open, None, true),
        NodeStackPlace::Alone,
    );

    // Act
    let none = NodePullRequestLine::stay_open_clause([]);
    let finished = NodePullRequestLine::stay_open_clause(&lines);
    let unnamed = NodePullRequestLine::stay_open_clause([&identityless]);

    // Assert
    assert_eq!(none, "");
    assert_eq!(finished, "");
    assert_eq!(unnamed, "");
}

#[test]
fn the_clause_names_the_open_pull_requests_per_forge() {
    // Arrange
    let one = |display_id, forge, is_draft| {
        NodePullRequestLine::stay_open_clause([&open_line(display_id, forge, is_draft)])
    };
    let many = |lines: &[NodePullRequestLine]| NodePullRequestLine::stay_open_clause(lines);
    let drafts = [
        open_line("#12", ForgeKind::GitHub, true),
        open_line("#13", ForgeKind::GitHub, true),
    ];
    let three = [
        open_line("!1", ForgeKind::GitLab, true),
        open_line("!2", ForgeKind::GitLab, true),
        open_line("!3", ForgeKind::GitLab, true),
    ];
    let mixed = [
        open_line("#12", ForgeKind::GitHub, true),
        open_line("!4", ForgeKind::GitLab, false),
        open_line("#13", ForgeKind::GitHub, true),
        open_line("#14", ForgeKind::GitHub, false),
    ];
    let long = (1..=8)
        .map(|number| open_line(&format!("#{number}"), ForgeKind::GitHub, true))
        .collect::<Vec<_>>();

    // Act
    let texts = [
        one("#12", ForgeKind::GitHub, true),
        one("!12", ForgeKind::GitLab, true),
        one("#12", ForgeKind::GitHub, false),
        many(&drafts),
        many(&three),
        many(&mixed),
        many(&long),
    ];

    // Assert
    assert_eq!(
        texts,
        [
            "The draft pull request #12 stays open and its remote branch is not deleted.",
            "The draft merge request !12 stays open and its remote branch is not deleted.",
            "The pull request #12 stays open and its remote branch is not deleted.",
            "The draft pull requests #12 and #13 stay open and their remote branches are not \
             deleted.",
            "The draft merge requests !1, !2 and !3 stay open and their remote branches are not \
             deleted.",
            "The draft pull requests #12 and #13, the merge request !4 and the pull request #14 \
             stay open and their remote branches are not deleted.",
            "The draft pull requests #1, #2, #3, #4, #5 and 3 more stay open and their remote \
             branches are not deleted.",
        ]
    );
}

#[test]
fn a_stored_identity_never_adds_a_row_to_the_clause() {
    // Arrange
    let line = open_line("#1\n\t2", ForgeKind::GitHub, true);

    // Act
    let clause = NodePullRequestLine::stay_open_clause([&line]);

    // Assert
    assert_eq!(
        clause,
        "The draft pull request #1 2 stays open and its remote branch is not deleted."
    );
}
