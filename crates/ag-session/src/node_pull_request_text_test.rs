//! Composed review request text: host lines first and intact whatever the
//! model wrote, bounded, stable, and free of anything a forge reads as a
//! reference in the host's own lines.

use super::{NodePullRequestBaseLine, NodePullRequestText, NodeTextCleaners};
use crate::{FORGE_MARKDOWN_MAX_CHARS, FORGE_TITLE_MAX_CHARS, TaskWorktreeId};

const HOST_LINE: &str = "Draft opened by Agentty for a graph node (worktree a1b2c3d4).";

fn worktree() -> TaskWorktreeId {
    TaskWorktreeId {
        session_id: "session".into(),
        worktree_id: "a1b2c3d4e5f6".into(),
    }
}

fn compose(message: Option<&str>, base: &NodePullRequestBaseLine) -> NodePullRequestText {
    NodePullRequestText::compose(&worktree(), message, base, NodeTextCleaners::FORGE)
}

fn main_branch() -> NodePullRequestBaseLine {
    NodePullRequestBaseLine::branch("main")
}

#[test]
fn a_message_gives_the_title_and_the_body_after_the_host_lines() {
    // Arrange, Act
    let text = compose(
        Some("Add the parser\n\nIt reads @alice's #12 format."),
        &main_branch(),
    );

    // Assert
    assert_eq!(text.title, "Add the parser");
    assert_eq!(
        text.body,
        format!("{HOST_LINE}\nBase: `main`.\n\nIt reads @ alice's # 12 format.")
    );
}

#[test]
fn no_message_or_one_that_cleans_to_nothing_falls_back_to_host_text() {
    // Arrange
    let cases = [None, Some(""), Some("\u{200b}\n\u{200b}"), Some("   \n   ")];

    for message in cases {
        // Act
        let text = compose(message, &main_branch());

        // Assert
        assert_eq!(text.title, "Agentty node a1b2c3d4", "{message:?}");
        assert_eq!(
            text.body,
            format!("{HOST_LINE}\nBase: `main`."),
            "{message:?}"
        );
    }
}

#[test]
fn model_text_cannot_alter_the_host_lines() {
    // Arrange: an unclosed fence, a link definition, a heading, a quick
    // action, and HTML in the model's body.
    let message = "Title\n~~~\n[x]: https://e.example\n# Heading\n/close\n<!-- -->";

    // Act
    let text = compose(Some(message), &main_branch());

    // Assert
    let mut lines = text.body.lines();
    assert_eq!(lines.next(), Some(HOST_LINE));
    assert_eq!(lines.next(), Some("Base: `main`."));
    assert_eq!(lines.next(), Some(""));
    assert!(text.body.ends_with("\n~~~"), "{}", text.body);
}

#[test]
fn a_stack_line_prints_the_display_id_as_stored_and_refuses_anything_else() {
    // Arrange
    let accepted = ["#12", "!12"];
    let refused = ["12", "#", "!x", "#12 more", "#1a", "@12"];

    for display_id in accepted {
        // Act
        let base = NodePullRequestBaseLine::stacked_on(display_id).expect("display id");
        let text = compose(None, &base);

        // Assert
        assert_eq!(text.body, format!("{HOST_LINE}\nStacked on {display_id}."));
    }
    for display_id in refused {
        // Act, Assert
        assert_eq!(
            NodePullRequestBaseLine::stacked_on(display_id),
            None,
            "{display_id}"
        );
    }
}

#[test]
fn a_base_branch_named_like_a_reference_reads_as_plain_text() {
    // Arrange: mentions, issue references, GitLab sigils, backticks, and a
    // name that cleans to nothing.
    let cases = [
        ("@alice", "Base: `@ alice`."),
        ("fix-#12", "Base: `fix-# 12`."),
        ("a%milestone$1&epic~x", "Base: `a% milestone$ 1& epic~ x`."),
        ("tick`s", "Base: `tick's`."),
        ("\u{200b}", "Base: `?`."),
    ];

    for (name, expected) in cases {
        // Act
        let text = compose(None, &NodePullRequestBaseLine::branch(name));

        // Assert
        assert_eq!(text.body.lines().nth(1), Some(expected), "{name:?}");
        assert!(
            !text.body.lines().any(|line| line.starts_with('/')),
            "{name:?}"
        );
    }
}

#[test]
fn composing_the_composed_model_part_again_changes_nothing() {
    // Arrange
    let message = "Fix #12 for @bob\n\n```mermaid\ngraph\n```\n![x](u) &amp; o/r#3";
    let first = compose(Some(message), &main_branch());
    let model = first
        .body
        .split_once("\n\n")
        .map(|(_, model)| model)
        .expect("model part");

    // Act
    let second = compose(Some(&format!("{}\n{model}", first.title)), &main_branch());

    // Assert
    assert_eq!(second, first);
}

#[test]
fn the_bounds_hold_with_the_host_lines_added() {
    // Arrange: a long title, and a long body that ends inside a fence.
    let message = format!(
        "{}\n```\n{}",
        "t".repeat(FORGE_TITLE_MAX_CHARS * 2),
        "word ".repeat(FORGE_MARKDOWN_MAX_CHARS)
    );

    // Act
    let text = compose(Some(&message), &NodePullRequestBaseLine::branch("main"));

    // Assert
    assert!(text.title.chars().count() <= FORGE_TITLE_MAX_CHARS);
    assert!(text.body.chars().count() <= FORGE_MARKDOWN_MAX_CHARS);
    assert!(text.body.starts_with(HOST_LINE));
    assert!(text.body.ends_with("\n```"), "the fence is still closed");
}

#[test]
fn composition_uses_the_cleaners_it_is_handed() {
    // Arrange: cleaners that keep nothing.
    let nothing = NodeTextCleaners {
        title: |_| None,
        body: |_| None,
    };

    // Act
    let text =
        NodePullRequestText::compose(&worktree(), Some("Title\nbody"), &main_branch(), nothing);

    // Assert
    assert_eq!(text.title, "Agentty node a1b2c3d4");
    assert_eq!(text.body, format!("{HOST_LINE}\nBase: `?`."));
}
