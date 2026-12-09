//! Review follow-up fixtures shared by the planner and review-watch suites.

use ag_forge::{
    ReviewCheckFailure, ReviewComment, ReviewCommentAnchorSide, ReviewCommentThread,
    ReviewRequestAttention,
};

/// Builds one unresolved reviewer thread with `comment_count` comments.
pub(crate) fn review_thread(id: &str, comment_count: usize) -> ReviewCommentThread {
    ReviewCommentThread {
        anchor_side: ReviewCommentAnchorSide::New,
        comments: vec![
            ReviewComment {
                author: "maintainer".to_string(),
                authored_by_current_user: false,
                body: "Handle the empty case.".to_string(),
            };
            comment_count
        ],
        id: id.to_string(),
        is_outdated: Some(false),
        is_resolved: false,
        line: Some(12),
        path: "src/lib.rs".to_string(),
        start_line: None,
    }
}

/// Builds one failed check with an optional details URL that the forge
/// cannot rerun.
pub(crate) fn failed_check(name: &str, web_url: Option<&str>) -> ReviewCheckFailure {
    ReviewCheckFailure {
        name: name.to_string(),
        outcome: "Failure".to_string(),
        rerun_id: None,
        web_url: web_url.map(str::to_string),
    }
}

/// Builds one failed check the forge can rerun through workflow run
/// `rerun_id`.
pub(crate) fn rerunnable_check(name: &str, rerun_id: &str) -> ReviewCheckFailure {
    ReviewCheckFailure {
        rerun_id: Some(rerun_id.to_string()),
        ..failed_check(name, None)
    }
}

/// Builds forge facts with conflicts, one thread, and one failed check.
pub(crate) fn busy_attention() -> ReviewRequestAttention {
    ReviewRequestAttention {
        failed_checks: vec![failed_check("test", None)],
        has_merge_conflict: true,
        has_pending_checks: false,
        head_commit: "abc123".to_string(),
        review_threads: vec![review_thread("thread-1", 1)],
        ..ReviewRequestAttention::default()
    }
}
