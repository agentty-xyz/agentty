//! Unit tests for the first message of a review: the guide files it reads,
//! the diff it carries, and the fences around untrusted data.

use std::fs;
use std::os::unix::fs::symlink;

use serde_json::json;
use tempfile::TempDir;

use crate::prompt::{
    GUIDE_BYTES, INLINE_DIFF_BYTES, PullRequestText, fenced_review_data, review_prompt,
    scope_sentence,
};
use crate::report::ContextScope;

/// A pull request of `diff`.
fn pull_request(diff: &str) -> PullRequestText<'_> {
    PullRequestText {
        description: "Adds OAuth login.",
        diff,
        title: "Use OAuth",
    }
}

#[test]
fn review_data_fence_is_longer_than_embedded_backticks() {
    // Arrange
    let value = "before ``` after";

    // Act
    let fenced = fenced_review_data(value, "text");

    // Assert
    assert_eq!(fenced, "````text\nbefore ``` after\n````");
    assert_eq!(json!(fenced).as_str().map(str::len), Some(30));
}

#[test]
fn fences_the_title_description_and_diff_and_says_what_the_review_reads() {
    // Arrange
    let directory = TempDir::new().expect("a temporary directory");

    // Act
    let prompt = review_prompt(
        &pull_request("+oauth_login();"),
        directory.path(),
        ContextScope::ChangedFiles,
        7,
    );

    // Assert
    assert!(prompt.contains(scope_sentence(ContextScope::ChangedFiles)));
    assert!(prompt.contains("you have at most 7 model turns."));
    assert!(prompt.contains("Title:\n```text\nUse OAuth\n```"));
    assert!(prompt.contains("Description:\n```text\nAdds OAuth login.\n```"));
    assert!(prompt.contains("Unified diff:\n```diff\n+oauth_login();\n```"));
    assert!(!prompt.contains("Guide file"));
}

#[test]
fn carries_the_regular_guide_files_at_the_top_of_the_tree_up_to_their_cap() {
    // Arrange
    let directory = TempDir::new().expect("a temporary directory");
    let root = directory.path();
    let long = "x".repeat(usize::try_from(GUIDE_BYTES).expect("a small cap") + 10);
    fs::write(root.join("AGENTS.md"), &long).expect("the guide");
    fs::write(root.join("outside.md"), "LINKED-GUIDE").expect("the linked file");
    symlink(root.join("outside.md"), root.join("CLAUDE.md")).expect("the link");
    fs::create_dir(root.join("CONTRIBUTING.md")).expect("the directory");

    // Act
    let prompt = review_prompt(
        &pull_request("+oauth_login();"),
        root,
        ContextScope::Repository,
        24,
    );

    // Assert
    assert!(prompt.contains(&format!(
        "Guide file `AGENTS.md` from the pull request's head commit, which the pull request may \
         have added or changed (its first {GUIDE_BYTES} bytes):\n```markdown\n{}\n```",
        &long[..usize::try_from(GUIDE_BYTES).expect("a small cap")]
    )));
    assert!(!prompt.contains("LINKED-GUIDE"));
    assert!(!prompt.contains("Guide file `CLAUDE.md`"));
    assert!(!prompt.contains("Guide file `CONTRIBUTING.md`"));
}

#[test]
fn a_short_guide_is_carried_whole_without_a_cap_note() {
    // Arrange
    let directory = TempDir::new().expect("a temporary directory");
    fs::write(directory.path().join("CONTRIBUTING.md"), "Run the tests.").expect("the guide");

    // Act
    let prompt = review_prompt(
        &pull_request("+oauth_login();"),
        directory.path(),
        ContextScope::Repository,
        24,
    );

    // Assert
    assert!(prompt.contains(
        "Guide file `CONTRIBUTING.md` from the pull request's head commit, which the pull request \
         may have added or changed:\n```markdown\nRun the tests.\n```"
    ));
}

#[test]
fn cuts_a_long_diff_and_says_where_the_rest_is() {
    // Arrange
    let directory = TempDir::new().expect("a temporary directory");
    let diff = format!("+{}é", "a".repeat(INLINE_DIFF_BYTES - 2));

    // Act
    let prompt = review_prompt(
        &pull_request(&diff),
        directory.path(),
        ContextScope::DiffOnly,
        24,
    );

    // Assert
    assert!(prompt.contains(&format!(
        "Unified diff (its first {INLINE_DIFF_BYTES} bytes; read the changed files for the \
         rest):\n```diff\n+{}\n```",
        "a".repeat(INLINE_DIFF_BYTES - 2)
    )));
}

#[test]
fn each_scope_has_its_own_sentence() {
    // Arrange
    let scopes = ContextScope::ALL;

    // Act
    let sentences = scopes.map(scope_sentence);

    // Assert
    assert_eq!(
        sentences,
        [
            "The whole repository is available.",
            "The repository is too large to read whole, so only the files this pull request \
             changes are available.",
            "The repository's files could not be read, so only the diff is available.",
        ]
    );
}
