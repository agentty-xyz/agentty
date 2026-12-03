//! Rewording plans follow the host's own commits only, from the first
//! unclean one up, and ask for nothing a second time.

use super::{
    RewordCommit, RewordPlan, is_clean_node_commit_message, reword_plan, reworded_wording,
};
use crate::clean_forge_commit_message;

const TRAILER: &str = "Co-Authored-By: [Agentty](https://github.com/agentty-xyz/agentty)";

const FALLBACK: &str = "Update node abc12345";

/// A message of a commit the host wrote, with `subject` and the trailer.
fn own(subject: &str) -> RewordCommit {
    RewordCommit::Message(format!("{subject}\n\n{TRAILER}\n"))
}

/// A message of a commit someone else wrote.
fn foreign(subject: &str) -> RewordCommit {
    RewordCommit::Message(format!("{subject}\n"))
}

fn plan(commits: &[RewordCommit]) -> RewordPlan {
    reword_plan(commits, TRAILER, FALLBACK)
}

fn reworded(changed: usize, messages: &[&str]) -> RewordPlan {
    RewordPlan::Reword {
        changed,
        messages: messages.iter().map(ToString::to_string).collect(),
    }
}

#[test]
fn clean_messages_need_no_reword_whoever_wrote_them() {
    // Arrange
    let none = [];
    let clean = [own("Add the api"), foreign("Fix it"), own("Add the ui")];

    // Act and assert
    assert_eq!(plan(&none), RewordPlan::Clean);
    assert_eq!(plan(&clean), RewordPlan::Clean);
}

#[test]
fn an_unclean_own_commit_is_cleaned_and_keeps_its_trailer() {
    // Arrange
    let commits = [own("Thanks @alice, closes #12")];

    // Act
    let planned = plan(&commits);

    // Assert
    assert_eq!(
        planned,
        reworded(1, &[&format!("Thanks @ alice, closes # 12\n\n{TRAILER}\n")])
    );
}

#[test]
fn commits_below_the_first_unclean_one_stay_and_clean_ones_above_keep_their_messages() {
    // Arrange: the host's own commits around an unclean one, and a foreign
    // clean commit below it, which stays whatever it is.
    let commits = [
        foreign("Start here"),
        own("Add the api"),
        own("Fix #12 for @alice"),
        own("Add the ui"),
        own("And @bob again"),
    ];

    // Act
    let planned = plan(&commits);

    // Assert
    assert_eq!(
        planned,
        reworded(
            2,
            &[
                "Start here\n",
                &format!("Add the api\n\n{TRAILER}\n"),
                &format!("Fix # 12 for @ alice\n\n{TRAILER}\n"),
                &format!("Add the ui\n\n{TRAILER}\n"),
                &format!("And @ bob again\n\n{TRAILER}\n"),
            ]
        )
    );
}

#[test]
fn a_message_that_keeps_its_original_bytes_when_clean_is_not_reflowed() {
    // Arrange: a clean message with a body and no final newline, above an
    // unclean one.
    let commits = [
        own("Unclean @alice"),
        RewordCommit::Message(format!("Add\n\nBody line\n\n{TRAILER}")),
    ];

    // Act
    let planned = plan(&commits);

    // Assert
    assert_eq!(
        planned,
        reworded(
            1,
            &[
                &format!("Unclean @ alice\n\n{TRAILER}\n"),
                &format!("Add\n\nBody line\n\n{TRAILER}"),
            ]
        )
    );
}

#[test]
fn a_message_that_cleans_to_nothing_becomes_the_fallback() {
    // Arrange: only invisible characters before the trailer.
    let commits = [RewordCommit::Message(format!("\u{200b}\n\n{TRAILER}\n"))];

    // Act
    let planned = plan(&commits);

    // Assert
    assert_eq!(
        planned,
        reworded(1, &[&format!("{FALLBACK}\n\n{TRAILER}\n")])
    );
}

#[test]
fn a_fallback_that_spells_a_reference_is_cleaned_too() {
    // Arrange
    let commits = [RewordCommit::Message(format!("\u{200b}\n\n{TRAILER}\n"))];

    // Act
    let planned = reword_plan(&commits, TRAILER, "Update node #12");

    // Assert
    assert_eq!(
        planned,
        reworded(1, &[&format!("Update node # 12\n\n{TRAILER}\n")])
    );
}

#[test]
fn an_unclean_commit_the_host_did_not_write_is_foreign() {
    // Arrange: no trailer, a trailer that is not on its own line after a
    // blank line, and a message the host cannot read.
    let commits = [
        [foreign("Thanks @alice")],
        [RewordCommit::Message(format!("Thanks @alice\n{TRAILER}\n"))],
        [RewordCommit::Unreadable],
    ];

    for commit in commits {
        // Act and assert
        assert_eq!(plan(&commit), RewordPlan::Foreign, "{commit:?}");
    }
}

#[test]
fn a_commit_the_host_did_not_write_above_an_unclean_one_is_foreign() {
    // Arrange: rewording the unclean commit rebuilds the clean foreign
    // commit above it, and the foreign one above that.
    let cases = [
        vec![own("Fix @alice"), foreign("Clean, but not ours")],
        vec![
            own("Add the api"),
            own("Fix @alice"),
            own("Add the ui"),
            RewordCommit::Unreadable,
        ],
    ];

    for commits in cases {
        // Act and assert
        assert_eq!(plan(&commits), RewordPlan::Foreign, "{commits:?}");
    }
}

#[test]
fn a_foreign_commit_below_an_unclean_own_one_is_left_alone() {
    // Arrange
    let commits = [foreign("Not ours"), own("Fix @alice")];

    // Act
    let planned = plan(&commits);

    // Assert
    assert_eq!(
        planned,
        reworded(1, &["Not ours\n", &format!("Fix @ alice\n\n{TRAILER}\n")])
    );
}

#[test]
fn rewording_is_a_fixed_point() {
    // Arrange: every message the plan writes is clean, so the next plan
    // asks for nothing.
    let commits = [
        own("Fix #12 for @alice"),
        own("Body\n\nSee https://github.com/o/r/pull/3 and GH-4"),
    ];
    let messages = match plan(&commits) {
        RewordPlan::Reword { messages, .. } => messages,
        RewordPlan::Clean | RewordPlan::Foreign => Vec::new(),
    };
    assert_eq!(messages.len(), 2);

    // Act
    let again = plan(
        &messages
            .into_iter()
            .map(RewordCommit::Message)
            .collect::<Vec<_>>(),
    );

    // Assert
    assert_eq!(again, RewordPlan::Clean);
}

#[test]
fn a_clean_message_is_the_cleaned_form_alone_or_before_the_trailer() {
    // Arrange
    let cleaned = clean_forge_commit_message("Add the api\n\nWhy").expect("cleaned");

    // Act and assert
    assert!(is_clean_node_commit_message(&cleaned, TRAILER));
    assert!(is_clean_node_commit_message(
        &format!("{cleaned}\n\n{TRAILER}\n"),
        TRAILER
    ));
    assert!(!is_clean_node_commit_message("Fix #12", TRAILER));
    assert!(!is_clean_node_commit_message(
        &format!("Fix #12\n\n{TRAILER}"),
        TRAILER
    ));
    assert!(!is_clean_node_commit_message("", TRAILER));
}

#[test]
fn the_chat_says_how_many_messages_were_reworded() {
    // Act and assert
    assert_eq!(
        reworded_wording("api", 1),
        "Reworded 1 commit message of node \"api\" so that none mentions anyone or references an \
         issue once published."
    );
    assert_eq!(
        reworded_wording("api", 3),
        "Reworded 3 commit messages of node \"api\" so that none mentions anyone or references an \
         issue once published."
    );
}
