//! Node commit progress wording tests.

use crate::domain::node_commit::{NodeCommitAttempt, NodeCommitProgress, NodeCommitStep};

#[test]
fn a_started_commit_reads_as_committing_with_no_attempts() {
    // Arrange
    let progress = NodeCommitProgress::start();

    // Act
    let label = progress.label();
    let lines = progress.detail_lines();

    // Assert
    assert_eq!(label, "committing");
    assert_eq!(lines, vec!["Commit: committing".to_string()]);
}

#[test]
fn a_failed_attempt_is_listed_under_the_step_that_repairs_it() {
    // Arrange
    let progress = NodeCommitProgress {
        attempts: vec![
            NodeCommitAttempt {
                error: "ruff failed".to_string(),
                max_attempts: 3,
                number: 1,
            },
            NodeCommitAttempt {
                error: "ruff failed again".to_string(),
                max_attempts: 3,
                number: 2,
            },
        ],
        step: NodeCommitStep::Resolving {
            attempt: 2,
            max_attempts: 3,
        },
    };

    // Act
    let label = progress.label();
    let lines = progress.detail_lines();

    // Assert
    assert_eq!(label, "fixing a commit failure, attempt 2/3");
    assert_eq!(
        lines,
        vec![
            "Commit: fixing a commit failure, attempt 2/3".to_string(),
            "Commit attempt 1/3 failed: ruff failed".to_string(),
            "Commit attempt 2/3 failed: ruff failed again".to_string(),
        ]
    );
}
