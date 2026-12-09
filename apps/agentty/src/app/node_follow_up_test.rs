//! Node pull request checks follow-up planner and fixer node tests.

use std::num::NonZeroU64;

use ag_forge::{ReviewCheckHold, ReviewCheckHoldReason, ReviewRequestAttention};
use ag_protocol::{ProtocolRequestProfile, TurnPrompt};
use ag_session::{
    EnvId, ExecutionGraph, ExecutionGraphStatus, GraphCompletionGate, GraphContext,
    GraphDependency, GraphExecutionProfile, GraphNode, GraphPostProcessing, GraphWorkspaceAccess,
    MAX_UNSETTLED_SESSION_NODES, SessionId, TaskWorktreeId, test_support,
};
use ag_store::{NODE_FOLLOW_UP_KEY_MAX_CHARS, NODE_FOLLOW_UP_KEYS_MAX, NodeFollowUpLedger};

use super::{
    FixerNodeError, FixerNodeSpec, FixersExhaustedReason, MAX_FIX_ATTEMPTS, NodeFollowUp,
    NodeFollowUpFacts, NodeFollowUpPlan, ReviewStage, fixer_node, plan_node_follow_up,
    start_follow_up,
};
use crate::app::review_follow_up::ReviewFollowUp;
use crate::app::review_follow_up::test_support::{failed_check, rerunnable_check, review_thread};

const HEAD: &str = "abc123";

/// The key noting that a poll saw [`green`]'s checks at [`HEAD`].
const SETTLED_GREEN: &str = "settled:abc123:2-0-0";

/// Facts of a node whose branches and pushed commit match the forge's head.
fn ready() -> NodeFollowUpFacts<'static> {
    NodeFollowUpFacts {
        branches_present: true,
        fixer_unsettled: false,
        graph_status: ExecutionGraphStatus::Running,
        local_head: HEAD,
        pushed_head: HEAD,
        review_stage: ReviewStage::Published,
        unsettled_nodes: 1,
        worktree_exists: true,
    }
}

/// [`ready`] for a pull request the forge shows as a draft.
fn drafting() -> NodeFollowUpFacts<'static> {
    NodeFollowUpFacts {
        review_stage: ReviewStage::Draft,
        ..ready()
    }
}

/// Forge facts of a head whose checks all finished and two succeeded.
fn green() -> ReviewRequestAttention {
    ReviewRequestAttention {
        head_commit: HEAD.to_string(),
        succeeded_check_count: 2,
        ..ReviewRequestAttention::default()
    }
}

/// Forge facts of finished checks, one failed and not rerunnable.
fn failing() -> ReviewRequestAttention {
    ReviewRequestAttention {
        failed_checks: vec![failed_check("test", None)],
        head_commit: HEAD.to_string(),
        ..ReviewRequestAttention::default()
    }
}

/// Forge facts of finished checks, one failed and rerunnable.
fn failing_rerunnable() -> ReviewRequestAttention {
    ReviewRequestAttention {
        failed_checks: vec![rerunnable_check("test", "run-1")],
        ..failing()
    }
}

fn ledger(fix_attempt_count: u32, handled_keys: &[&str]) -> NodeFollowUpLedger {
    NodeFollowUpLedger {
        fix_attempt_count,
        handled_keys: handled_keys.iter().map(ToString::to_string).collect(),
    }
}

fn waits(ledger: NodeFollowUpLedger) -> NodeFollowUpPlan {
    NodeFollowUpPlan {
        action: None,
        ledger,
    }
}

/// The plan of a second poll that reads `attention` again after a first one
/// from `ledger` only noted the finished checks.
fn plan_after_seeing(
    attention: &ReviewRequestAttention,
    ledger: &NodeFollowUpLedger,
    facts: &NodeFollowUpFacts<'_>,
) -> NodeFollowUpPlan {
    let seen = plan_node_follow_up(attention, ledger, facts);
    assert_eq!(seen.action, None);

    plan_node_follow_up(attention, &seen.ledger, facts)
}

#[test]
fn finished_failing_checks_start_a_fix_once_per_head() {
    // Arrange
    let attention = failing();
    let fixer_done = NodeFollowUpFacts {
        fixer_unsettled: false,
        ..ready()
    };

    // Act
    let first = plan_node_follow_up(&attention, &NodeFollowUpLedger::default(), &ready());
    let again = plan_node_follow_up(&attention, &first.ledger, &fixer_done);

    // Assert
    assert_eq!(
        first,
        NodeFollowUpPlan {
            action: Some(NodeFollowUp::Fix {
                failed_checks: vec![failed_check("test", None)],
                head_commit: HEAD.to_string(),
            }),
            ledger: ledger(1, &["checks:abc123"]),
        }
    );
    assert_eq!(
        again.action,
        Some(NodeFollowUp::Leave {
            failed_checks: vec![failed_check("test", None)],
            head_commit: HEAD.to_string(),
        })
    );
    assert_eq!(
        again.ledger,
        ledger(1, &["checks:abc123", "checks-left:abc123"])
    );
}

#[test]
fn checks_are_neither_rerun_nor_left_while_a_fixer_has_not_settled() {
    // Arrange
    let fixing = NodeFollowUpFacts {
        fixer_unsettled: true,
        ..ready()
    };
    let after_fix = ledger(1, &["checks:abc123"]);
    let rerun_requested = ledger(
        1,
        &["checks:abc123", "rerun:abc123", "rerun-started:abc123"],
    );

    // Act
    let leave = plan_node_follow_up(&failing(), &after_fix, &fixing);
    let rerun = plan_node_follow_up(&failing_rerunnable(), &after_fix, &fixing);
    let left = plan_node_follow_up(&failing_rerunnable(), &rerun_requested, &fixing);
    let first_fix = plan_node_follow_up(&failing(), &NodeFollowUpLedger::default(), &fixing);

    // Assert
    assert_eq!(leave, waits(after_fix.clone()));
    assert_eq!(rerun, waits(after_fix));
    assert_eq!(left, waits(rerun_requested));
    assert!(matches!(first_fix.action, Some(NodeFollowUp::Fix { .. })));
}

#[test]
fn pending_checks_and_passing_checks_wait() {
    // Arrange
    let pending = ReviewRequestAttention {
        has_pending_checks: true,
        ..failing()
    };
    let passing = ReviewRequestAttention {
        failed_checks: Vec::new(),
        succeeded_check_count: 3,
        ..failing()
    };
    let known = ledger(1, &["checks:abc123"]);

    // Act
    let while_pending = plan_node_follow_up(&pending, &NodeFollowUpLedger::default(), &ready());
    let while_passing = plan_node_follow_up(&passing, &known, &ready());

    // Assert
    assert_eq!(while_pending, waits(NodeFollowUpLedger::default()));
    assert_eq!(while_passing, waits(known));
}

#[test]
fn checks_a_fix_left_failing_are_rerun_once_and_then_left() {
    // Arrange
    let attention = failing_rerunnable();
    let failing_failed_checks = || vec![rerunnable_check("test", "run-1")];

    // Act
    let rerun = plan_node_follow_up(&attention, &ledger(1, &["checks:abc123"]), &ready());
    let first_report = plan_node_follow_up(&attention, &rerun.ledger, &ready());
    let second_report = plan_node_follow_up(&attention, &first_report.ledger, &ready());
    let settled = plan_node_follow_up(&attention, &second_report.ledger, &ready());

    // Assert
    assert_eq!(
        rerun.action,
        Some(NodeFollowUp::Rerun {
            failed_checks: failing_failed_checks(),
            head_commit: HEAD.to_string(),
        })
    );
    assert_eq!(rerun.ledger, ledger(1, &["checks:abc123", "rerun:abc123"]));
    assert_eq!(
        first_report,
        waits(ledger(
            1,
            &["checks:abc123", "rerun:abc123", "rerun-awaited:abc123"]
        ))
    );
    assert_eq!(
        second_report.action,
        Some(NodeFollowUp::Leave {
            failed_checks: failing_failed_checks(),
            head_commit: HEAD.to_string(),
        })
    );
    assert_eq!(
        second_report.ledger,
        ledger(
            1,
            &[
                "checks:abc123",
                "rerun:abc123",
                "rerun-awaited:abc123",
                "rerun-started:abc123",
                "checks-left:abc123",
            ]
        )
    );
    assert_eq!(settled, waits(second_report.ledger));
}

#[test]
fn checks_running_again_after_a_rerun_mark_it_started() {
    // Arrange
    let running = ReviewRequestAttention {
        has_pending_checks: true,
        ..failing_rerunnable()
    };
    let ledger_after_rerun = ledger(1, &["checks:abc123", "rerun:abc123"]);

    // Act
    let plan = plan_node_follow_up(&running, &ledger_after_rerun, &ready());

    // Assert
    assert_eq!(
        plan,
        waits(ledger(
            1,
            &["checks:abc123", "rerun:abc123", "rerun-started:abc123"]
        ))
    );
}

#[test]
fn the_fourth_failing_head_reports_exhausted_fixers_once() {
    // Arrange
    let attention = failing();
    let used = ledger(MAX_FIX_ATTEMPTS, &["checks:old"]);

    // Act
    let exhausted = plan_node_follow_up(&attention, &used, &ready());
    let afterwards = plan_node_follow_up(&attention, &exhausted.ledger, &ready());

    // Assert
    assert_eq!(
        exhausted,
        NodeFollowUpPlan {
            action: Some(NodeFollowUp::FixersExhausted {
                failed_checks: vec![failed_check("test", None)],
                head_commit: HEAD.to_string(),
                reason: FixersExhaustedReason::AttemptsUsed,
            }),
            ledger: ledger(MAX_FIX_ATTEMPTS, &["checks:abc123"]),
        }
    );
    assert!(matches!(
        afterwards.action,
        Some(NodeFollowUp::Leave { .. })
    ));
    assert_eq!(afterwards.ledger.fix_attempt_count, MAX_FIX_ATTEMPTS);
}

#[test]
fn exhausted_fixers_still_rerun_checks_the_forge_can_rerun() {
    // Arrange
    let attention = failing_rerunnable();
    let used = ledger(MAX_FIX_ATTEMPTS, &[]);

    // Act
    let exhausted = plan_node_follow_up(&attention, &used, &ready());
    let afterwards = plan_node_follow_up(&attention, &exhausted.ledger, &ready());

    // Assert
    assert!(matches!(
        exhausted.action,
        Some(NodeFollowUp::FixersExhausted { .. })
    ));
    assert!(matches!(
        afterwards.action,
        Some(NodeFollowUp::Rerun { .. })
    ));
}

#[test]
fn fixers_are_exhausted_without_attempts_left_a_worktree_or_a_graph_with_room() {
    // Arrange
    let attention = failing();
    let cases = [
        (
            NodeFollowUpFacts {
                worktree_exists: false,
                ..ready()
            },
            0,
            FixersExhaustedReason::WorktreeGone,
        ),
        (
            NodeFollowUpFacts {
                graph_status: ExecutionGraphStatus::Cancelled,
                worktree_exists: false,
                ..ready()
            },
            1,
            FixersExhaustedReason::WorktreeGone,
        ),
        (
            NodeFollowUpFacts {
                graph_status: ExecutionGraphStatus::Cancelled,
                ..ready()
            },
            0,
            FixersExhaustedReason::GraphCanceled,
        ),
        (
            NodeFollowUpFacts {
                graph_status: ExecutionGraphStatus::Paused,
                unsettled_nodes: MAX_UNSETTLED_SESSION_NODES,
                worktree_exists: false,
                ..ready()
            },
            2,
            FixersExhaustedReason::WorktreeGone,
        ),
        (
            NodeFollowUpFacts {
                unsettled_nodes: MAX_UNSETTLED_SESSION_NODES,
                ..ready()
            },
            0,
            FixersExhaustedReason::SessionPoolFull,
        ),
        (
            NodeFollowUpFacts {
                worktree_exists: false,
                ..ready()
            },
            MAX_FIX_ATTEMPTS,
            FixersExhaustedReason::AttemptsUsed,
        ),
    ];

    for (facts, attempts, reason) in cases {
        // Act
        let plan = plan_node_follow_up(&attention, &ledger(attempts, &[]), &facts);

        // Assert
        assert_eq!(
            plan.action,
            Some(NodeFollowUp::FixersExhausted {
                failed_checks: vec![failed_check("test", None)],
                head_commit: HEAD.to_string(),
                reason,
            }),
            "{facts:?}"
        );
        assert_eq!(plan.ledger, ledger(attempts, &["checks:abc123"]));
    }
}

#[test]
fn a_fix_starts_in_any_graph_that_is_neither_canceled_nor_paused_with_room_left() {
    // Arrange
    let statuses = [
        ExecutionGraphStatus::Blocked,
        ExecutionGraphStatus::Completed,
        ExecutionGraphStatus::Failed,
        ExecutionGraphStatus::Running,
    ];

    for graph_status in statuses {
        // Act
        let plan = plan_node_follow_up(
            &failing(),
            &ledger(2, &[]),
            &NodeFollowUpFacts {
                graph_status,
                unsettled_nodes: MAX_UNSETTLED_SESSION_NODES - 1,
                ..ready()
            },
        );

        // Assert
        assert!(
            matches!(plan.action, Some(NodeFollowUp::Fix { .. })),
            "{graph_status:?}"
        );
        assert_eq!(plan.ledger.fix_attempt_count, MAX_FIX_ATTEMPTS);
    }
}

#[test]
fn a_paused_graph_is_asked_to_resume_once_and_the_fix_starts_after_it_resumes() {
    // Arrange
    let paused = NodeFollowUpFacts {
        graph_status: ExecutionGraphStatus::Paused,
        ..ready()
    };

    // Act
    let asked = plan_node_follow_up(&failing(), &ledger(1, &[]), &paused);
    let again = plan_node_follow_up(&failing(), &asked.ledger, &paused);
    let resumed = plan_node_follow_up(&failing(), &asked.ledger, &ready());

    // Assert
    assert_eq!(
        asked,
        NodeFollowUpPlan {
            action: Some(NodeFollowUp::AwaitResume {
                failed_checks: vec![failed_check("test", None)],
                head_commit: HEAD.to_string(),
            }),
            ledger: ledger(1, &["fix-resume:abc123"]),
        }
    );
    assert_eq!(again, waits(asked.ledger));
    assert!(matches!(resumed.action, Some(NodeFollowUp::Fix { .. })));
    assert_eq!(
        resumed.ledger,
        ledger(2, &["fix-resume:abc123", "checks:abc123"])
    );
}

#[test]
fn nothing_happens_unless_local_pushed_and_forge_heads_agree() {
    // Arrange
    let stale = ledger(1, &["checks:old", "rerun:old", "restack-conflict:base"]);
    let behind = NodeFollowUpFacts {
        local_head: "def456",
        ..ready()
    };
    let unpushed = NodeFollowUpFacts {
        pushed_head: "def456",
        ..ready()
    };
    let unreported = ReviewRequestAttention {
        head_commit: String::new(),
        ..failing()
    };
    let blank = NodeFollowUpFacts {
        local_head: "",
        pushed_head: "",
        ..ready()
    };

    // Act
    let plans = [
        plan_node_follow_up(&failing(), &stale, &behind),
        plan_node_follow_up(&failing(), &stale, &unpushed),
        plan_node_follow_up(&unreported, &stale, &blank),
    ];

    // Assert
    for plan in plans {
        assert_eq!(plan, waits(stale.clone()));
    }
}

#[test]
fn a_restack_fix_key_outlives_the_commits_that_replace_other_keys() {
    // Arrange: a fixer of a restack holds the ledger's key of its new base.
    let held = ledger(0, &["restack-fix:base", "checks:old"]);

    // Act
    let plan = plan_node_follow_up(&failing(), &held, &ready());

    // Assert
    assert_eq!(
        plan.ledger,
        ledger(1, &["restack-fix:base", "checks:abc123"])
    );
}

#[test]
fn a_conflict_is_reported_once_and_ignored_while_a_branch_is_missing_from_the_remote() {
    // Arrange
    let attention = ReviewRequestAttention {
        has_merge_conflict: true,
        ..failing()
    };
    let absent = NodeFollowUpFacts {
        branches_present: false,
        ..ready()
    };
    let known = ledger(0, &["restack-conflict:base"]);

    // Act
    let missing_branch = plan_node_follow_up(&attention, &known, &absent);
    let reported = plan_node_follow_up(&attention, &known, &ready());
    let afterwards = plan_node_follow_up(&attention, &reported.ledger, &absent);
    let then_fixed = plan_node_follow_up(&attention, &reported.ledger, &ready());

    // Assert
    assert!(matches!(
        missing_branch.action,
        Some(NodeFollowUp::Fix { .. })
    ));
    assert_eq!(
        missing_branch.ledger,
        ledger(1, &["restack-conflict:base", "checks:abc123"])
    );
    assert_eq!(
        reported.action,
        Some(NodeFollowUp::ReportConflict {
            head_commit: HEAD.to_string(),
        })
    );
    assert_eq!(
        reported.ledger,
        ledger(0, &["restack-conflict:base", "conflict:abc123"])
    );
    assert!(matches!(afterwards.action, Some(NodeFollowUp::Fix { .. })));
    assert_eq!(then_fixed.action, afterwards.action);
}

#[test]
fn review_threads_are_never_acted_on() {
    // Arrange
    let attention = ReviewRequestAttention {
        review_threads: vec![review_thread("thread-1", 2)],
        ..failing()
    };
    let only_threads = ReviewRequestAttention {
        failed_checks: Vec::new(),
        ..attention.clone()
    };

    // Act
    let with_checks = plan_node_follow_up(&attention, &NodeFollowUpLedger::default(), &ready());
    let without = plan_node_follow_up(&only_threads, &NodeFollowUpLedger::default(), &ready());

    // Assert
    assert!(matches!(with_checks.action, Some(NodeFollowUp::Fix { .. })));
    assert_eq!(with_checks.ledger, ledger(1, &["checks:abc123"]));
    assert_eq!(without, waits(NodeFollowUpLedger::default()));
}

#[test]
fn keys_of_replaced_commits_are_dropped_and_the_restack_key_stays() {
    // Arrange
    let held = ledger(
        2,
        &[
            "checks:old",
            "restack-conflict:base",
            "thread:thread-1:1",
            "checks-left:old",
        ],
    );

    // Act
    let plan = plan_node_follow_up(&failing(), &held, &ready());

    // Assert
    assert!(matches!(plan.action, Some(NodeFollowUp::Fix { .. })));
    assert_eq!(
        plan.ledger,
        ledger(3, &["restack-conflict:base", "checks:abc123"])
    );
}

#[test]
fn a_ledger_the_store_would_refuse_starts_no_action() {
    // Arrange
    let long_head = "a".repeat(200);
    let long = ReviewRequestAttention {
        head_commit: long_head.clone(),
        ..failing()
    };
    let long_facts = NodeFollowUpFacts {
        local_head: &long_head,
        pushed_head: &long_head,
        ..ready()
    };
    let restack_keys = (0..NODE_FOLLOW_UP_KEYS_MAX)
        .map(|index| format!("restack-conflict:{index}"))
        .collect::<Vec<_>>();
    let full = NodeFollowUpLedger {
        fix_attempt_count: 0,
        handled_keys: restack_keys,
    };

    // The longest head whose `checks:` and `rerun:` keys fit, whose progress
    // keys do not.
    let edge_head = "b".repeat(NODE_FOLLOW_UP_KEY_MAX_CHARS - "checks:".len());
    let edge = ReviewRequestAttention {
        head_commit: edge_head.clone(),
        ..failing_rerunnable()
    };
    let edge_facts = NodeFollowUpFacts {
        local_head: &edge_head,
        pushed_head: &edge_head,
        ..ready()
    };
    let awaiting_progress = NodeFollowUpLedger {
        fix_attempt_count: 1,
        handled_keys: vec![format!("checks:{edge_head}"), format!("rerun:{edge_head}")],
    };

    // Act
    let too_long = plan_node_follow_up(&long, &NodeFollowUpLedger::default(), &long_facts);
    let too_many = plan_node_follow_up(&failing(), &full, &ready());
    let too_progress = plan_node_follow_up(&edge, &awaiting_progress, &edge_facts);

    // Assert
    assert_eq!(too_long, waits(NodeFollowUpLedger::default()));
    assert_eq!(too_many, waits(full));
    assert_eq!(too_progress, waits(awaiting_progress));
}

#[test]
fn a_review_with_threads_is_handled_like_its_failed_checks() {
    // Arrange
    let mut next = NodeFollowUpLedger::default();
    let follow_up = ReviewFollowUp::AddressReview {
        failed_checks: vec![failed_check("test", None)],
        head_commit: HEAD.to_string(),
        threads: vec![review_thread("thread-1", 1)],
    };

    // Act
    let action = start_follow_up(follow_up, &ready(), &mut next);

    // Assert
    assert!(matches!(action, Some(NodeFollowUp::Fix { .. })));
    assert_eq!(next, ledger(1, &["checks:abc123"]));
}

fn held_check(name: &str, reason: ReviewCheckHoldReason) -> ReviewCheckHold {
    ReviewCheckHold {
        name: name.to_string(),
        reason,
        web_url: None,
    }
}

#[test]
fn a_green_draft_is_marked_ready_once_per_head() {
    // Arrange
    let skipped_beside_success = ReviewRequestAttention {
        has_only_skipped_checks: false,
        ..green()
    };

    // Act
    let seen = plan_node_follow_up(&green(), &NodeFollowUpLedger::default(), &drafting());
    let first = plan_node_follow_up(&green(), &seen.ledger, &drafting());
    let again = plan_node_follow_up(&green(), &first.ledger, &drafting());
    let beside_seen = plan_node_follow_up(
        &skipped_beside_success,
        &NodeFollowUpLedger::default(),
        &drafting(),
    );
    let beside = plan_node_follow_up(&skipped_beside_success, &beside_seen.ledger, &drafting());

    // Assert
    assert_eq!(seen, waits(ledger(0, &[SETTLED_GREEN])));
    assert_eq!(
        first,
        NodeFollowUpPlan {
            action: Some(NodeFollowUp::MarkReady {
                head_commit: HEAD.to_string(),
            }),
            ledger: ledger(0, &[SETTLED_GREEN, "ready:abc123"]),
        }
    );
    assert_eq!(again, waits(ledger(0, &[SETTLED_GREEN, "ready:abc123"])));
    assert_eq!(beside.action, first.action);
}

#[test]
fn a_draft_waits_for_a_second_poll_with_the_same_checks_before_any_outcome() {
    // Arrange
    let fast = ReviewRequestAttention {
        succeeded_check_count: 1,
        ..green()
    };
    let none = ReviewRequestAttention {
        succeeded_check_count: 0,
        ..green()
    };
    let pending = ReviewRequestAttention {
        has_pending_checks: true,
        ..fast.clone()
    };
    let held = ReviewRequestAttention {
        held_checks: vec![held_check("deploy", ReviewCheckHoldReason::Cancelled)],
        ..green()
    };
    let skipped = ReviewRequestAttention {
        has_only_skipped_checks: true,
        succeeded_check_count: 0,
        ..green()
    };

    // Act
    let early_none = plan_node_follow_up(&none, &NodeFollowUpLedger::default(), &drafting());
    let early_fast = plan_node_follow_up(&fast, &NodeFollowUpLedger::default(), &drafting());
    let joined = plan_node_follow_up(&green(), &early_fast.ledger, &drafting());
    let queued = plan_node_follow_up(&pending, &early_fast.ledger, &drafting());
    let after_queue = plan_node_follow_up(&fast, &queued.ledger, &drafting());
    let early_held = plan_node_follow_up(&held, &NodeFollowUpLedger::default(), &drafting());
    let early_skipped = plan_node_follow_up(&skipped, &NodeFollowUpLedger::default(), &drafting());

    // Assert
    assert_eq!(early_none, waits(ledger(0, &["settled:abc123:0-0-0"])));
    assert_eq!(early_fast, waits(ledger(0, &["settled:abc123:1-0-0"])));
    assert_eq!(joined, waits(ledger(0, &[SETTLED_GREEN])));
    assert_eq!(queued, waits(NodeFollowUpLedger::default()));
    assert_eq!(after_queue, waits(ledger(0, &["settled:abc123:1-0-0"])));
    assert_eq!(early_held, waits(ledger(0, &["settled:abc123:2-1-0"])));
    assert_eq!(early_skipped, waits(ledger(0, &["settled:abc123:0-0-1"])));
}

#[test]
fn a_failure_or_conflict_between_two_polls_restarts_the_wait() {
    // Arrange
    let seen = ledger(0, &[SETTLED_GREEN]);
    let conflicting = ReviewRequestAttention {
        has_merge_conflict: true,
        ..green()
    };
    let failed = ReviewRequestAttention {
        failed_checks: vec![failed_check("test", None)],
        ..green()
    };

    // Act
    let after_conflict = plan_node_follow_up(&conflicting, &seen, &drafting());
    let after_failure = plan_node_follow_up(&failed, &seen, &drafting());

    // Assert
    assert_eq!(after_conflict.ledger, ledger(0, &["conflict:abc123"]));
    assert_eq!(after_failure.ledger, ledger(1, &["checks:abc123"]));
}

#[test]
fn a_draft_is_not_marked_ready_without_a_succeeded_check() {
    // Arrange
    let attention = ReviewRequestAttention {
        succeeded_check_count: 0,
        has_only_skipped_checks: false,
        ..green()
    };

    // Act
    let plan = plan_after_seeing(&attention, &NodeFollowUpLedger::default(), &drafting());

    // Assert
    assert_eq!(
        plan.action,
        Some(NodeFollowUp::ReportNoChecks {
            head_commit: HEAD.to_string(),
        })
    );
}

#[test]
fn a_draft_is_not_marked_ready_while_checks_run_fail_or_conflict() {
    // Arrange
    let pending = ReviewRequestAttention {
        has_pending_checks: true,
        ..green()
    };
    let failed = ReviewRequestAttention {
        failed_checks: vec![failed_check("test", None)],
        ..green()
    };
    let conflicting = ReviewRequestAttention {
        has_merge_conflict: true,
        ..green()
    };
    let after_failure = ledger(1, &["checks:abc123", "checks-left:abc123"]);
    let after_conflict = ledger(0, &["conflict:abc123"]);

    // Act
    let while_pending = plan_node_follow_up(&pending, &NodeFollowUpLedger::default(), &drafting());
    let after_leaving = plan_node_follow_up(&failed, &after_failure, &drafting());
    let while_conflicting = plan_node_follow_up(&conflicting, &after_conflict, &drafting());

    // Assert
    assert_eq!(while_pending, waits(NodeFollowUpLedger::default()));
    assert_eq!(after_leaving, waits(after_failure));
    assert_eq!(while_conflicting, waits(after_conflict));
}

#[test]
fn a_conflict_with_a_missing_branch_does_not_hold_a_green_draft_back() {
    // Arrange
    let conflicting = ReviewRequestAttention {
        has_merge_conflict: true,
        ..green()
    };
    let absent = NodeFollowUpFacts {
        branches_present: false,
        ..drafting()
    };

    // Act
    let plan = plan_after_seeing(&conflicting, &NodeFollowUpLedger::default(), &absent);

    // Assert
    assert!(matches!(plan.action, Some(NodeFollowUp::MarkReady { .. })));
}

#[test]
fn a_pull_request_that_is_not_a_draft_is_left_alone() {
    // Arrange
    let held = ReviewRequestAttention {
        held_checks: vec![held_check("deploy", ReviewCheckHoldReason::Cancelled)],
        ..green()
    };
    let skipped = ReviewRequestAttention {
        has_only_skipped_checks: true,
        succeeded_check_count: 0,
        ..green()
    };
    let none = ReviewRequestAttention {
        succeeded_check_count: 0,
        ..green()
    };

    // Act
    let plans = [green(), held, skipped, none]
        .map(|attention| plan_node_follow_up(&attention, &NodeFollowUpLedger::default(), &ready()));

    // Assert
    for plan in plans {
        assert_eq!(plan, waits(NodeFollowUpLedger::default()));
    }
}

#[test]
fn a_draft_waits_while_a_fixer_has_not_settled_or_the_heads_disagree() {
    // Arrange
    let fixing = NodeFollowUpFacts {
        fixer_unsettled: true,
        ..drafting()
    };
    let behind = NodeFollowUpFacts {
        local_head: "older",
        ..drafting()
    };

    // Act
    let while_fixing = plan_node_follow_up(&green(), &NodeFollowUpLedger::default(), &fixing);
    let while_behind = plan_node_follow_up(&green(), &NodeFollowUpLedger::default(), &behind);

    // Assert
    assert_eq!(while_fixing, waits(NodeFollowUpLedger::default()));
    assert_eq!(while_behind, waits(NodeFollowUpLedger::default()));
}

#[test]
fn held_checks_are_reported_once_and_never_marked_ready() {
    // Arrange
    let held = ReviewRequestAttention {
        held_checks: vec![
            held_check("deploy", ReviewCheckHoldReason::WaitsForPerson),
            held_check("build", ReviewCheckHoldReason::Cancelled),
        ],
        ..green()
    };

    // Act
    let first = plan_after_seeing(&held, &NodeFollowUpLedger::default(), &drafting());
    let again = plan_node_follow_up(&held, &first.ledger, &drafting());

    // Assert
    let keys = ["settled:abc123:2-2-0", "held:abc123"];
    assert_eq!(
        first,
        NodeFollowUpPlan {
            action: Some(NodeFollowUp::ReportHeld {
                head_commit: HEAD.to_string(),
                held_checks: held.held_checks,
            }),
            ledger: ledger(0, &keys),
        }
    );
    assert_eq!(again, waits(ledger(0, &keys)));
}

#[test]
fn skipped_checks_and_no_checks_are_each_reported_once() {
    // Arrange
    let skipped = ReviewRequestAttention {
        has_only_skipped_checks: true,
        succeeded_check_count: 0,
        ..green()
    };
    let none = ReviewRequestAttention {
        succeeded_check_count: 0,
        ..green()
    };

    // Act
    let skipped_first = plan_after_seeing(&skipped, &NodeFollowUpLedger::default(), &drafting());
    let skipped_again = plan_node_follow_up(&skipped, &skipped_first.ledger, &drafting());
    let none_first = plan_after_seeing(&none, &NodeFollowUpLedger::default(), &drafting());
    let none_again = plan_node_follow_up(&none, &none_first.ledger, &drafting());
    let skipped_keys = ["settled:abc123:0-0-1", "skipped:abc123"];
    let none_keys = ["settled:abc123:0-0-0", "no-checks:abc123"];

    // Assert
    assert_eq!(
        skipped_first.action,
        Some(NodeFollowUp::ReportOnlySkipped {
            head_commit: HEAD.to_string(),
        })
    );
    assert_eq!(skipped_first.ledger, ledger(0, &skipped_keys));
    assert_eq!(skipped_again, waits(ledger(0, &skipped_keys)));
    assert_eq!(
        none_first.action,
        Some(NodeFollowUp::ReportNoChecks {
            head_commit: HEAD.to_string(),
        })
    );
    assert_eq!(none_first.ledger, ledger(0, &none_keys));
    assert_eq!(none_again, waits(ledger(0, &none_keys)));
}

#[test]
fn a_head_that_turns_green_after_a_notice_is_marked_ready_and_old_keys_are_dropped() {
    // Arrange
    let none = ReviewRequestAttention {
        succeeded_check_count: 0,
        ..green()
    };
    let reported = ledger(1, &["no-checks:abc123", "ready:older", "checks:older"]);

    // Act
    let reported_again = plan_node_follow_up(&none, &reported, &drafting());
    let green_now = plan_after_seeing(&green(), &reported, &drafting());

    // Assert
    assert_eq!(reported_again, waits(ledger(1, &["no-checks:abc123"])));
    assert_eq!(
        green_now.action,
        Some(NodeFollowUp::MarkReady {
            head_commit: HEAD.to_string(),
        })
    );
    assert_eq!(
        green_now.ledger,
        ledger(1, &["no-checks:abc123", SETTLED_GREEN, "ready:abc123"])
    );
}

#[test]
fn a_fix_that_turns_the_checks_green_leads_to_marking_the_draft_ready() {
    // Arrange
    let after_fix = plan_node_follow_up(&failing(), &NodeFollowUpLedger::default(), &drafting());
    let fixed = ReviewRequestAttention {
        head_commit: "def456".to_string(),
        ..green()
    };
    let fixed_facts = NodeFollowUpFacts {
        local_head: "def456",
        pushed_head: "def456",
        ..drafting()
    };

    // Act
    let marked = plan_after_seeing(&fixed, &after_fix.ledger, &fixed_facts);

    // Assert
    assert!(matches!(after_fix.action, Some(NodeFollowUp::Fix { .. })));
    assert_eq!(
        marked.action,
        Some(NodeFollowUp::MarkReady {
            head_commit: "def456".to_string(),
        })
    );
    assert_eq!(
        marked.ledger,
        ledger(1, &["settled:def456:2-0-0", "ready:def456"])
    );
}

#[test]
fn a_green_head_whose_keys_the_store_would_refuse_is_left_alone() {
    // Arrange
    let head = "a".repeat(NODE_FOLLOW_UP_KEY_MAX_CHARS);
    let attention = ReviewRequestAttention {
        head_commit: head.clone(),
        ..green()
    };
    let facts = NodeFollowUpFacts {
        local_head: &head,
        pushed_head: &head,
        ..drafting()
    };

    // Act
    let plan = plan_node_follow_up(&attention, &NodeFollowUpLedger::default(), &facts);

    // Assert
    assert_eq!(plan, waits(NodeFollowUpLedger::default()));
}

fn session() -> SessionId {
    "session".into()
}

fn worktree() -> TaskWorktreeId {
    TaskWorktreeId::for_node(&session(), "graph", "owner")
}

/// A top-level writer working in its own task worktree.
fn owner() -> GraphNode {
    let mut node = GraphNode {
        env_id: EnvId::TaskWorktree(worktree()),
        ..test_support::graph_node("owner", "session")
    };
    node.execution = GraphExecutionProfile {
        context: GraphContext::TaskConversation {
            task_id: "owner:task".to_string(),
        },
        post_processing: GraphPostProcessing::SessionWorkflow,
        response_profile: ProtocolRequestProfile::SessionTurn,
        shared_budget_id: None,
        workspace_access: GraphWorkspaceAccess::ExclusiveWrite,
    };
    node.outputs = Vec::new();

    node
}

fn fixer_request() -> TurnPrompt {
    TurnPrompt::from_agent_data("Fix the failed checks.".to_string())
}

fn spec<'a>(
    owner: &'a GraphNode,
    definition: &'a ag_session::AgentDefinition,
    request: &'a TurnPrompt,
) -> FixerNodeSpec<'a> {
    FixerNodeSpec {
        attempt: 2,
        definition,
        generation: 3,
        graph_nodes: &[],
        objective: "Fix the checks of the pull request",
        owner,
        request,
    }
}

#[test]
fn a_fixer_is_a_child_of_its_owner_in_its_worktree_depending_on_it_alone() {
    // Arrange
    let owner = owner();
    let definition = test_support::agent_definition("fixer");
    let request = fixer_request();
    let worktree = worktree();
    let prefix = &worktree.worktree_id[..8];

    // Act
    let node = fixer_node(&spec(&owner, &definition, &request)).expect("fixer");

    // Assert
    assert_eq!(node.id, format!("fix-{prefix}-3-2"));
    assert_eq!(node.parent_id.as_deref(), Some("owner"));
    assert_eq!(node.env_id, owner.env_id);
    assert_eq!(node.agent, owner.agent);
    assert_eq!(node.definition, definition);
    assert_eq!(node.objective, "Fix the checks of the pull request");
    assert_eq!(node.request, request);
    assert_eq!(
        node.dependencies,
        vec![GraphDependency {
            gate: GraphCompletionGate::ExecutionSucceeded,
            node_id: "owner".to_string(),
        }]
    );
    assert_eq!((node.inputs.len(), node.outputs.len()), (0, 0));
    assert_eq!(
        node.execution.context,
        GraphContext::TaskConversation {
            task_id: node.id.clone(),
        }
    );
    assert_eq!(
        node.execution.post_processing,
        GraphPostProcessing::SessionWorkflow
    );
    assert_eq!(
        node.execution.response_profile,
        ProtocolRequestProfile::SessionTurn
    );
    assert_eq!(
        node.execution.workspace_access,
        GraphWorkspaceAccess::ExclusiveWrite
    );
    assert_eq!(
        node.execution.shared_budget_id,
        owner.execution.shared_budget_id
    );
}

#[test]
fn each_fixer_expands_the_owner_graph_and_shares_the_owner_budget() {
    // Arrange
    let mut owner = owner();
    owner.execution.shared_budget_id = Some("graph:calls".to_string());
    let definition = test_support::agent_definition("fixer");
    let request = fixer_request();
    let graph = ExecutionGraph {
        id: "graph".to_string(),
        nodes: vec![owner.clone()],
        revision: NonZeroU64::MIN,
        session_id: session(),
    };
    let attempts = 1..=MAX_FIX_ATTEMPTS;

    // Act
    let expanded = attempts.fold(graph, |graph, attempt| {
        let fixer = fixer_node(&FixerNodeSpec {
            attempt,
            ..spec(&owner, &definition, &request)
        })
        .expect("fixer");

        assert_eq!(
            fixer.execution.shared_budget_id.as_deref(),
            Some("graph:calls")
        );

        graph.expand(vec![fixer]).expect("expansion validates")
    });

    // Assert
    assert_eq!(expanded.nodes.len(), 1 + MAX_FIX_ATTEMPTS as usize);
}

#[test]
fn a_fixer_needs_bounded_numbers_and_a_top_level_owner_in_a_worktree() {
    // Arrange
    let owner = owner();
    let definition = test_support::agent_definition("fixer");
    let request = fixer_request();
    let child = GraphNode {
        parent_id: Some("root".to_string()),
        ..owner.clone()
    };
    let session_node = test_support::graph_node("owner", "session");
    let read_only = ag_session::AgentDefinition {
        read_only: true,
        ..definition.clone()
    };
    let cases = [
        (
            FixerNodeSpec {
                attempt: 0,
                ..spec(&owner, &definition, &request)
            },
            FixerNodeError::AttemptOutOfBounds,
        ),
        (
            FixerNodeSpec {
                attempt: MAX_FIX_ATTEMPTS + 1,
                ..spec(&owner, &definition, &request)
            },
            FixerNodeError::AttemptOutOfBounds,
        ),
        (
            FixerNodeSpec {
                generation: 0,
                ..spec(&owner, &definition, &request)
            },
            FixerNodeError::GenerationOutOfBounds,
        ),
        (
            spec(&child, &definition, &request),
            FixerNodeError::OwnerIsChild,
        ),
        (
            spec(&owner, &read_only, &request),
            FixerNodeError::DefinitionReadOnly,
        ),
        (
            spec(&session_node, &definition, &request),
            FixerNodeError::OwnerWithoutWorktree,
        ),
    ];

    for (spec, expected) in cases {
        // Act
        let result = fixer_node(&spec);

        // Assert
        assert_eq!(result, Err(expected));
    }
}

#[test]
fn a_fixer_already_in_the_graph_is_not_added_again_and_a_clashing_identity_is_refused() {
    // Arrange
    let owner = owner();
    let other_owner = GraphNode {
        id: "other".to_string(),
        ..owner.clone()
    };
    let definition = test_support::agent_definition("fixer");
    let request = fixer_request();
    let fixer = fixer_node(&spec(&owner, &definition, &request)).expect("fixer");
    let stranger = GraphNode {
        parent_id: Some("other".to_string()),
        ..fixer.clone()
    };
    let held = [owner.clone(), fixer];
    let clashing = [owner.clone(), other_owner, stranger];

    // Act
    let again = fixer_node(&FixerNodeSpec {
        graph_nodes: &held,
        ..spec(&owner, &definition, &request)
    });
    let clash = fixer_node(&FixerNodeSpec {
        graph_nodes: &clashing,
        ..spec(&owner, &definition, &request)
    });
    let next_attempt = fixer_node(&FixerNodeSpec {
        attempt: 3,
        graph_nodes: &held,
        ..spec(&owner, &definition, &request)
    });

    // Assert
    assert_eq!(again, Err(FixerNodeError::AlreadyAdded));
    assert_eq!(clash, Err(FixerNodeError::IdentityTaken));
    assert!(next_attempt.is_ok());
}

#[test]
fn each_fixer_refusal_reads_as_a_reason() {
    // Arrange
    let errors = [
        FixerNodeError::AlreadyAdded,
        FixerNodeError::AttemptOutOfBounds,
        FixerNodeError::DefinitionReadOnly,
        FixerNodeError::GenerationOutOfBounds,
        FixerNodeError::IdentityTaken,
        FixerNodeError::OwnerIsChild,
        FixerNodeError::OwnerWithoutWorktree,
    ];

    // Act
    let reasons = errors.map(|error| error.to_string());

    // Assert
    assert_eq!(
        reasons,
        [
            "the fixer is already in the graph",
            "the fixer's attempt is out of bounds",
            "the node's agent cannot change files",
            "the fixer's attempt is out of bounds",
            "another node already has the fixer's identity",
            "the node owns no worktree",
            "the node owns no worktree",
        ]
    );
}
