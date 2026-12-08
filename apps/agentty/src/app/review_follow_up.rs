//! Review follow-up planning: which automatic follow-up a watched review
//! request needs next, and the keys that remember what was already attempted.
//!
//! The planner is pure. It reads the forge facts of one report and the keys
//! already handled, and selects at most one follow-up. The review-watch
//! reducer starts it and stores its keys, which persist across restarts, so
//! every key string is part of the stored format.

use std::collections::HashSet;

use ag_forge::{ReviewCheckFailure, ReviewCommentThread, ReviewRequestAttention};

/// One automatic follow-up selected from a watched review request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ReviewFollowUp {
    /// Evaluates trusted reviewer threads, and any failed checks ready at the
    /// same time, in one agent turn, so a problem reported by both is fixed
    /// once and its threads still resolve.
    AddressReview {
        /// Checks that failed for `head_commit`; empty while checks are
        /// pending or their failures were already attempted.
        failed_checks: Vec<ReviewCheckFailure>,
        /// Commit the checks ran against.
        head_commit: String,
        /// Unresolved threads awaiting a response.
        threads: Vec<ReviewCommentThread>,
    },
    /// Fixes completed failing checks in one agent turn.
    FixChecks {
        /// Checks that failed for `head_commit`.
        failed_checks: Vec<ReviewCheckFailure>,
        /// Commit the checks ran against.
        head_commit: String,
    },
    /// Reports checks that still fail after every automatic attempt, so the
    /// user knows review watch stopped acting on them.
    LeaveChecks {
        /// Checks that still fail for `head_commit`.
        failed_checks: Vec<ReviewCheckFailure>,
        /// Commit the checks ran against.
        head_commit: String,
    },
    /// Asks the forge to rerun checks that still fail after an agent turn
    /// left the head commit unchanged, such as flaky or unrelated failures.
    RerunChecks {
        /// Failed checks the forge can rerun.
        failed_checks: Vec<ReviewCheckFailure>,
        /// Commit the checks ran against.
        head_commit: String,
    },
    /// Syncs the session branch to resolve conflicts with its target.
    ResolveConflicts {
        /// Conflicting source-branch head commit.
        head_commit: String,
    },
}

impl ReviewFollowUp {
    /// Selects the highest-priority follow-up not yet attempted.
    ///
    /// Conflicts come first because syncing replaces the head commit and
    /// reruns checks. Review threads come next and never wait for checks;
    /// failed checks join them when every check has finished, so one turn
    /// sees each problem once. Checks alone also wait until none is pending.
    /// Each conflict or check result is attempted once per head commit and
    /// each thread once per comment count, so an unsuccessful attempt is not
    /// repeated until the forge state changes.
    ///
    /// Checks that still fail at the same head commit after that turn were
    /// not fixed by a new commit, so the forge reruns the rerunnable ones
    /// once. Checks that fail after that rerun has run, or that cannot be
    /// rerun, are left to the user with one notice.
    pub(crate) fn plan(
        attention: &ReviewRequestAttention,
        handled_keys: &[String],
    ) -> Option<Self> {
        let is_unhandled = |key: &String| !handled_keys.contains(key);
        let head_commit = attention.head_commit.clone();
        if attention.has_merge_conflict && is_unhandled(&conflict_key(&head_commit)) {
            return Some(Self::ResolveConflicts { head_commit });
        }

        let has_finished_failures =
            !attention.has_pending_checks && !attention.failed_checks.is_empty();
        let failed_checks = if has_finished_failures && is_unhandled(&checks_key(&head_commit)) {
            attention.failed_checks.clone()
        } else {
            Vec::new()
        };
        let threads = attention
            .review_threads
            .iter()
            .filter(|thread| is_unhandled(&thread_key(thread)))
            .cloned()
            .collect::<Vec<_>>();
        if !threads.is_empty() {
            return Some(Self::AddressReview {
                failed_checks,
                head_commit,
                threads,
            });
        }

        if !failed_checks.is_empty() {
            return Some(Self::FixChecks {
                failed_checks,
                head_commit,
            });
        }
        if !has_finished_failures {
            return None;
        }

        let rerunnable_checks = attention
            .failed_checks
            .iter()
            .filter(|check| check.rerun_id.is_some())
            .cloned()
            .collect::<Vec<_>>();
        if !rerunnable_checks.is_empty() {
            if is_unhandled(&rerun_key(&head_commit)) {
                return Some(Self::RerunChecks {
                    failed_checks: rerunnable_checks,
                    head_commit,
                });
            }
            // Until the rerun is known to have run, a report may predate
            // it, so its failures are not yet its result.
            if is_unhandled(&rerun_started_key(&head_commit)) {
                return None;
            }
        }

        is_unhandled(&checks_left_key(&head_commit)).then(|| Self::LeaveChecks {
            failed_checks: attention.failed_checks.clone(),
            head_commit,
        })
    }

    /// Returns whether this follow-up acts on checks that an earlier attempt
    /// already tried to fix, and so must wait until the forge reports that
    /// attempt's commit.
    pub(crate) fn follows_up_attempted_checks(&self) -> bool {
        matches!(self, Self::LeaveChecks { .. } | Self::RerunChecks { .. })
    }

    /// Returns the keys that mark this follow-up as attempted.
    pub(crate) fn handled_keys(&self) -> Vec<String> {
        match self {
            Self::AddressReview {
                failed_checks,
                head_commit,
                threads,
            } => threads
                .iter()
                .map(thread_key)
                .chain((!failed_checks.is_empty()).then(|| checks_key(head_commit)))
                .collect(),
            Self::FixChecks { head_commit, .. } => vec![checks_key(head_commit)],
            Self::LeaveChecks { head_commit, .. } => vec![checks_left_key(head_commit)],
            Self::RerunChecks { head_commit, .. } => vec![rerun_key(head_commit)],
            Self::ResolveConflicts { head_commit } => vec![conflict_key(head_commit)],
        }
    }
}

/// Returns the handled keys that still describe `attention`: attempts at its
/// head commit and at reported threads in their current conversation state.
///
/// Keys for replaced commits and for threads that moved on or left the report
/// are dropped, so the remembered keys stay bounded by the forge report and a
/// key that still applies is never evicted.
pub(crate) fn retain_current_keys(
    handled_keys: &[String],
    attention: &ReviewRequestAttention,
) -> Vec<String> {
    let current_keys = [
        conflict_key(&attention.head_commit),
        checks_key(&attention.head_commit),
        rerun_key(&attention.head_commit),
        rerun_awaited_key(&attention.head_commit),
        rerun_started_key(&attention.head_commit),
        checks_left_key(&attention.head_commit),
    ]
    .into_iter()
    .chain(attention.review_threads.iter().map(thread_key))
    .collect::<HashSet<_>>();

    handled_keys
        .iter()
        .filter(|key| current_keys.contains(*key))
        .cloned()
        .collect()
}

/// Remembers how far a rerun requested at `attention`'s head has progressed,
/// so later failures count as that rerun's result rather than a report that
/// predates it.
///
/// The forge showing checks running marks the rerun started. The first
/// report of finished failures after the request may predate the rerun, so
/// it only marks the rerun awaited. A later one marks it started, because a
/// fast rerun can run and fail between two reports without ever being
/// reported as running. Callers skip reports applied while the rerun
/// requests are still being sent.
pub(crate) fn record_rerun_progress(
    handled_keys: &mut Vec<String>,
    attention: &ReviewRequestAttention,
) {
    let head_commit = &attention.head_commit;
    let started_key = rerun_started_key(head_commit);
    if !handled_keys.contains(&rerun_key(head_commit)) || handled_keys.contains(&started_key) {
        return;
    }

    let awaited_key = rerun_awaited_key(head_commit);
    if attention.has_pending_checks {
        handled_keys.push(started_key);
    } else if !attention.failed_checks.is_empty() {
        let progress_key = if handled_keys.contains(&awaited_key) {
            started_key
        } else {
            awaited_key
        };
        handled_keys.push(progress_key);
    }
}

/// Key for one conflict-resolution attempt at `head_commit`.
pub(crate) fn conflict_key(head_commit: &str) -> String {
    format!("conflict:{head_commit}")
}

/// Key for one failed-check attempt at `head_commit`.
pub(crate) fn checks_key(head_commit: &str) -> String {
    format!("checks:{head_commit}")
}

/// Key for one forge rerun of failed checks at `head_commit`.
pub(crate) fn rerun_key(head_commit: &str) -> String {
    format!("rerun:{head_commit}")
}

/// Key for the first report of finished failures after a rerun was
/// requested at `head_commit`, which may predate that rerun.
pub(crate) fn rerun_awaited_key(head_commit: &str) -> String {
    format!("rerun-awaited:{head_commit}")
}

/// Key for the forge having run checks again after a rerun at `head_commit`.
pub(crate) fn rerun_started_key(head_commit: &str) -> String {
    format!("rerun-started:{head_commit}")
}

/// Key for the notice that leaves failed checks at `head_commit` to the user.
pub(crate) fn checks_left_key(head_commit: &str) -> String {
    format!("checks-left:{head_commit}")
}

/// Key for one attempt at a thread in its current conversation state.
pub(crate) fn thread_key(thread: &ReviewCommentThread) -> String {
    format!("thread:{}:{}", thread.id, thread.comments.len())
}

#[cfg(test)]
#[path = "review_follow_up_test.rs"]
mod tests;

#[cfg(test)]
#[path = "review_follow_up_support_test.rs"]
pub(super) mod test_support;
