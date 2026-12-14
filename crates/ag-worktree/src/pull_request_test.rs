//! Tests of reading a branch's pull requests from a scripted `gh`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use crate::host::Host;
use crate::pull_request::PullRequest;

/// Commit the worktree is on.
const HEAD: &str = "1111111111111111111111111111111111111111";

/// A `gh` that gives one answer and records how it was asked.
struct Gh {
    answer: Result<String, String>,
    asked: RefCell<Vec<(String, Vec<String>, PathBuf)>>,
}

impl Gh {
    fn answering(answer: &str) -> Self {
        Self {
            answer: Ok(answer.to_owned()),
            asked: RefCell::default(),
        }
    }

    fn ask(&self) -> PullRequest {
        PullRequest::ask(self, Path::new("/worktree"), "feature", HEAD)
    }
}

impl Host for Gh {
    fn output(
        &self,
        program: &str,
        arguments: &[&str],
        directory: &Path,
    ) -> Result<String, String> {
        self.asked.borrow_mut().push((
            program.to_owned(),
            arguments
                .iter()
                .map(|&argument| argument.to_owned())
                .collect(),
            directory.to_path_buf(),
        ));

        self.answer.clone()
    }
}

#[test]
fn asks_gh_in_the_worktree_for_every_pull_request_of_the_branch() {
    // Arrange
    let gh = Gh::answering("[]");

    // Act
    let pull_request = gh.ask();

    // Assert
    assert_eq!(pull_request, PullRequest::Missing);
    assert_eq!(
        *gh.asked.borrow(),
        [(
            "gh".to_owned(),
            [
                "pr",
                "list",
                "--head",
                "feature",
                "--state",
                "all",
                "--json",
                "state,headRefOid"
            ]
            .map(str::to_owned)
            .to_vec(),
            PathBuf::from("/worktree"),
        )]
    );
}

#[test]
fn reads_each_state_against_the_head() {
    // Arrange
    let answers = [
        (
            format!(r#"[{{"headRefOid":"{HEAD}","state":"MERGED"}}]"#),
            PullRequest::Merged,
        ),
        (
            r#"[{"headRefOid":"2222","state":"MERGED"}]"#.to_owned(),
            PullRequest::MergedElsewhere,
        ),
        (
            format!(r#"[{{"headRefOid":"{HEAD}","state":"OPEN"}}]"#),
            PullRequest::Open,
        ),
        (
            format!(r#"[{{"headRefOid":"{HEAD}","state":"CLOSED"}}]"#),
            PullRequest::Closed,
        ),
    ];

    for (answer, expected) in answers {
        // Act
        let pull_request = Gh::answering(&answer).ask();

        // Assert
        assert_eq!(pull_request, expected, "{answer}");
    }
}

#[test]
fn the_pull_request_that_says_most_decides_among_several() {
    // Arrange
    let closed = r#"{"headRefOid":"2222","state":"CLOSED"}"#;
    let elsewhere = r#"{"headRefOid":"2222","state":"MERGED"}"#;
    let open = r#"{"headRefOid":"3333","state":"OPEN"}"#;
    let merged = format!(r#"{{"headRefOid":"{HEAD}","state":"MERGED"}}"#);
    let answers = [
        (
            format!("[{closed},{elsewhere}]"),
            PullRequest::MergedElsewhere,
        ),
        (format!("[{open},{elsewhere},{closed}]"), PullRequest::Open),
        (format!("[{closed},{open},{merged}]"), PullRequest::Merged),
    ];

    for (answer, expected) in answers {
        // Act
        let pull_request = Gh::answering(&answer).ask();

        // Assert
        assert_eq!(pull_request, expected, "{answer}");
    }
}

#[test]
fn an_answer_that_does_not_read_is_unknown() {
    // Arrange
    let answers = [
        "",
        "no pull requests",
        r#"{"headRefOid":"2222","state":"MERGED"}"#,
        r#"[{"state":"MERGED"}]"#,
        r#"[{"headRefOid":"2222","state":"DRAFT"}]"#,
    ];

    for answer in answers {
        // Act
        let pull_request = Gh::answering(answer).ask();

        // Assert
        assert_eq!(pull_request, PullRequest::Unknown, "{answer}");
    }
}

#[test]
fn a_gh_that_fails_is_unknown() {
    // Arrange
    let gh = Gh {
        answer: Err("Failed to run gh: No such file or directory".to_owned()),
        asked: RefCell::default(),
    };

    // Act
    let pull_request = gh.ask();

    // Assert
    assert_eq!(pull_request, PullRequest::Unknown);
}

#[test]
fn only_a_merge_of_the_head_lands_and_every_other_answer_has_its_own_reason() {
    // Arrange
    let unmerged = [
        PullRequest::Unasked,
        PullRequest::Unknown,
        PullRequest::Missing,
        PullRequest::Closed,
        PullRequest::MergedElsewhere,
        PullRequest::Open,
    ];

    // Act
    let landed = PullRequest::Merged.unmerged();
    let mut reasons: Vec<&str> = unmerged
        .into_iter()
        .filter_map(PullRequest::unmerged)
        .collect();
    reasons.sort_unstable();
    reasons.dedup();

    // Assert
    assert_eq!(landed, None);
    assert_eq!(reasons.len(), unmerged.len());
}
