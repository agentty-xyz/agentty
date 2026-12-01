//! Review follow-up planner tests.

use ag_forge::ReviewRequestAttention;

use super::test_support::{busy_attention, failed_check, rerunnable_check, review_thread};
use super::{
    ReviewFollowUp, checks_key, checks_left_key, conflict_key, rerun_awaited_key, rerun_key,
    rerun_started_key, retain_current_keys, thread_key,
};

#[test]
fn plan_prefers_conflicts_then_threads_with_completed_failed_checks() {
    // Arrange
    let attention = busy_attention();
    let conflict_handled = vec!["conflict:abc123".to_string()];
    let comments_handled = vec![
        "conflict:abc123".to_string(),
        "thread:thread-1:1".to_string(),
    ];
    let checks_handled = vec![
        "conflict:abc123".to_string(),
        "thread:thread-1:1".to_string(),
        "checks:abc123".to_string(),
    ];
    let everything_handled = [
        checks_handled.clone(),
        vec!["checks-left:abc123".to_string()],
    ]
    .concat();

    // Act
    let conflict = ReviewFollowUp::plan(&attention, &[]);
    let comments = ReviewFollowUp::plan(&attention, &conflict_handled);
    let checks = ReviewFollowUp::plan(&attention, &comments_handled);
    let left = ReviewFollowUp::plan(&attention, &checks_handled);
    let nothing = ReviewFollowUp::plan(&attention, &everything_handled);

    // Assert
    assert_eq!(
        conflict,
        Some(ReviewFollowUp::ResolveConflicts {
            head_commit: "abc123".to_string(),
        })
    );
    assert_eq!(
        comments,
        Some(ReviewFollowUp::AddressReview {
            failed_checks: vec![failed_check("test", None)],
            head_commit: "abc123".to_string(),
            threads: vec![review_thread("thread-1", 1)],
        })
    );
    assert_eq!(
        checks,
        Some(ReviewFollowUp::FixChecks {
            failed_checks: vec![failed_check("test", None)],
            head_commit: "abc123".to_string(),
        })
    );
    assert_eq!(
        left,
        Some(ReviewFollowUp::LeaveChecks {
            failed_checks: vec![failed_check("test", None)],
            head_commit: "abc123".to_string(),
        })
    );
    assert_eq!(nothing, None);
}

#[test]
fn plan_reruns_rerunnable_checks_once_before_leaving_unfixed_checks_to_the_user() {
    // Arrange
    let attention = ReviewRequestAttention {
        failed_checks: vec![rerunnable_check("test", "101"), failed_check("sonar", None)],
        head_commit: "abc123".to_string(),
        ..ReviewRequestAttention::default()
    };
    let pending = ReviewRequestAttention {
        has_pending_checks: true,
        ..attention.clone()
    };
    let passing = ReviewRequestAttention {
        failed_checks: Vec::new(),
        ..attention.clone()
    };
    let fix_attempted = vec!["checks:abc123".to_string()];
    let rerun_requested = vec!["checks:abc123".to_string(), "rerun:abc123".to_string()];
    let rerun_started = [
        rerun_requested.clone(),
        vec!["rerun-started:abc123".to_string()],
    ]
    .concat();

    // Act
    let rerun = ReviewFollowUp::plan(&attention, &fix_attempted);
    let rerun_not_yet_started = ReviewFollowUp::plan(&attention, &rerun_requested);
    let rerun_pending = ReviewFollowUp::plan(&pending, &rerun_started);
    let rerun_passed = ReviewFollowUp::plan(&passing, &rerun_started);
    let left = ReviewFollowUp::plan(&attention, &rerun_started);

    // Assert
    assert_eq!(
        rerun,
        Some(ReviewFollowUp::RerunChecks {
            failed_checks: vec![rerunnable_check("test", "101")],
            head_commit: "abc123".to_string(),
        })
    );
    assert_eq!(rerun_not_yet_started, None);
    assert_eq!(rerun_pending, None);
    assert_eq!(rerun_passed, None);
    assert_eq!(
        left,
        Some(ReviewFollowUp::LeaveChecks {
            failed_checks: vec![rerunnable_check("test", "101"), failed_check("sonar", None)],
            head_commit: "abc123".to_string(),
        })
    );
}

#[test]
fn plan_waits_for_pending_checks_and_retries_after_forge_state_changes() {
    // Arrange
    let handled_keys = vec!["checks:abc123".to_string(), "thread:thread-1:1".to_string()];
    let pending = ReviewRequestAttention {
        failed_checks: vec![failed_check("test", None)],
        has_pending_checks: true,
        head_commit: "abc123".to_string(),
        ..ReviewRequestAttention::default()
    };
    let new_head = ReviewRequestAttention {
        failed_checks: vec![failed_check("test", None)],
        head_commit: "def456".to_string(),
        ..ReviewRequestAttention::default()
    };
    let follow_up = ReviewRequestAttention {
        head_commit: "abc123".to_string(),
        review_threads: vec![review_thread("thread-1", 2)],
        ..ReviewRequestAttention::default()
    };

    // Act
    let pending_plan = ReviewFollowUp::plan(&pending, &[]);
    let new_head_plan = ReviewFollowUp::plan(&new_head, &handled_keys);
    let follow_up_plan = ReviewFollowUp::plan(&follow_up, &handled_keys);

    // Assert
    assert_eq!(pending_plan, None);
    assert_eq!(
        new_head_plan,
        Some(ReviewFollowUp::FixChecks {
            failed_checks: vec![failed_check("test", None)],
            head_commit: "def456".to_string(),
        })
    );
    assert_eq!(
        follow_up_plan,
        Some(ReviewFollowUp::AddressReview {
            failed_checks: Vec::new(),
            head_commit: "abc123".to_string(),
            threads: vec![review_thread("thread-1", 2)],
        })
    );
}

#[test]
fn plan_addresses_threads_without_failed_checks_that_are_pending_or_already_attempted() {
    // Arrange
    let pending = ReviewRequestAttention {
        failed_checks: vec![failed_check("test", None)],
        has_pending_checks: true,
        head_commit: "abc123".to_string(),
        review_threads: vec![review_thread("thread-1", 1)],
        ..ReviewRequestAttention::default()
    };
    let attempted = ReviewRequestAttention {
        has_pending_checks: false,
        ..pending.clone()
    };
    let checks_handled = vec!["checks:abc123".to_string()];
    let expected = Some(ReviewFollowUp::AddressReview {
        failed_checks: Vec::new(),
        head_commit: "abc123".to_string(),
        threads: vec![review_thread("thread-1", 1)],
    });

    // Act
    let pending_plan = ReviewFollowUp::plan(&pending, &[]);
    let attempted_plan = ReviewFollowUp::plan(&attempted, &checks_handled);

    // Assert
    assert_eq!(pending_plan, expected);
    assert_eq!(attempted_plan, expected);
}

#[test]
fn retained_keys_match_the_current_head_commit_and_thread_states() {
    // Arrange
    let attention = ReviewRequestAttention {
        head_commit: "abc123".to_string(),
        review_threads: vec![review_thread("thread-1", 2), review_thread("thread-2", 1)],
        ..ReviewRequestAttention::default()
    };
    let handled_keys = [
        "conflict:old456",
        "checks:old456",
        "thread:thread-1:1",
        "thread:thread-gone:1",
        "thread:thread-2:1",
        "checks:abc123",
        "rerun:old456",
        "rerun:abc123",
        "rerun-awaited:old456",
        "rerun-awaited:abc123",
        "rerun-started:old456",
        "rerun-started:abc123",
        "checks-left:old456",
        "checks-left:abc123",
        "conflict:abc123",
    ]
    .map(str::to_string);

    // Act
    let retained_keys = retain_current_keys(&handled_keys, &attention);

    // Assert
    assert_eq!(
        retained_keys,
        [
            "thread:thread-2:1",
            "checks:abc123",
            "rerun:abc123",
            "rerun-awaited:abc123",
            "rerun-started:abc123",
            "checks-left:abc123",
            "conflict:abc123"
        ]
    );
}

#[test]
fn keys_keep_the_string_format_stored_with_watched_sessions() {
    // Arrange
    let thread = review_thread("thread-1", 2);

    // Act
    let keys = [
        conflict_key("abc123"),
        checks_key("abc123"),
        rerun_key("abc123"),
        rerun_awaited_key("abc123"),
        rerun_started_key("abc123"),
        checks_left_key("abc123"),
        thread_key(&thread),
    ];

    // Assert
    assert_eq!(
        keys,
        [
            "conflict:abc123",
            "checks:abc123",
            "rerun:abc123",
            "rerun-awaited:abc123",
            "rerun-started:abc123",
            "checks-left:abc123",
            "thread:thread-1:2",
        ]
    );
}
