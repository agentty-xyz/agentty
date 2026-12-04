//! Restacks follow each cause bottom up and only for settled branches, and a
//! restack a crash interrupted finishes, is abandoned, or is stuck.

use super::{
    RESTACK_CONFLICT_KEY_PREFIX, RETARGETED_KEY_PREFIX, RestackBase, RestackCause, RestackFacts,
    RestackMerge, RestackPlan, RestackRecovery, RestackRecoveryFacts, plan_restacks,
    recover_restack, restack_conflict_key, restack_conflict_wording, restack_stuck_wording,
    retargeted_key,
};
use crate::TaskWorktreeId;

/// The worktree `id` of session `s`.
fn worktree(id: &str) -> TaskWorktreeId {
    TaskWorktreeId {
        session_id: "s".into(),
        worktree_id: id.into(),
    }
}

/// The branch of worktree `id`.
fn branch(id: &str) -> String {
    format!("wt/{id}")
}

/// A settled worktree `id` built on `base` at `base_commit`, holding and
/// having pushed `head`.
fn settled(id: &str, base: RestackBase, base_commit: &str, head: &str) -> RestackFacts {
    RestackFacts {
        base,
        base_commit: base_commit.into(),
        branch: branch(id),
        is_dirty: false,
        is_node_running: false,
        is_restacking: false,
        local_head: head.into(),
        merged_into: None,
        pushed_commit: Some(head.into()),
        worktree: worktree(id),
    }
}

/// The base of the node worktree `id`.
fn on_node(id: &str) -> RestackBase {
    RestackBase::Node(worktree(id))
}

/// The base `main`, with the forge's conflict report and its remote tip.
fn on_main(has_conflict: bool, remote_tip: Option<&str>) -> RestackBase {
    RestackBase::Branch {
        branch: "main".into(),
        has_conflict,
        remote_tip: remote_tip.map(Into::into),
    }
}

/// A merged worktree `id` whose pull request merged into `into` with the
/// fetched tip `remote_tip`.
fn merged(id: &str, base: RestackBase, into: &str, remote_tip: Option<&str>) -> RestackFacts {
    RestackFacts {
        merged_into: Some(RestackMerge {
            branch: into.into(),
            remote_tip: remote_tip.map(Into::into),
        }),
        ..settled(id, base, "m0", &format!("{id}1"))
    }
}

/// The base of a node worktree on the node `below`, whose pull request
/// merged into `into` at the fetched tip `remote_tip`.
fn on_merged_node(below: &str, into: &str, remote_tip: Option<&str>) -> RestackBase {
    RestackBase::MergedNode {
        below: worktree(below),
        merge: RestackMerge {
            branch: into.into(),
            remote_tip: remote_tip.map(Into::into),
        },
    }
}

/// The restack of worktree `id`, built on the node `below` if any, for
/// `cause` from `from_base` onto `onto`.
fn plan(
    id: &str,
    below: Option<&str>,
    cause: RestackCause,
    from_base: &str,
    onto: (&str, &str),
) -> RestackPlan {
    RestackPlan {
        below: below.map(worktree),
        cause,
        from_base: from_base.into(),
        onto_commit: onto.0.into(),
        onto_ref: onto.1.into(),
        worktree: worktree(id),
    }
}

/// Asserts that each named case's facts plan exactly its restacks.
fn assert_plans(cases: Vec<(&str, Vec<RestackFacts>, Vec<RestackPlan>)>) {
    for (name, facts, expected) in cases {
        // Act
        let plans = plan_restacks(&facts);

        // Assert
        assert_eq!(plans, expected, "{name}");
    }
}

#[test]
fn a_moved_node_base_moves_the_branch() {
    // Arrange
    let amended_a = settled("a", on_main(false, Some("m0")), "m0", "a2");
    let cases = vec![
        (
            "an amended base moves the branch onto its pushed commit",
            vec![amended_a.clone(), settled("b", on_node("a"), "a1", "b1")],
            vec![plan(
                "b",
                Some("a"),
                RestackCause::BaseAmended,
                "a1",
                ("a2", &branch("a")),
            )],
        ),
        (
            "a base on its pushed commit moves nothing",
            vec![amended_a.clone(), settled("b", on_node("a"), "a2", "b1")],
            vec![],
        ),
        (
            "a base never pushed moves nothing",
            vec![
                RestackFacts {
                    pushed_commit: None,
                    ..amended_a
                },
                settled("b", on_node("a"), "a1", "b1"),
            ],
            vec![],
        ),
        (
            "an unsettled base still moves its dependent onto its pushed commit",
            vec![
                RestackFacts {
                    is_dirty: true,
                    local_head: "a3".into(),
                    ..settled("a", on_main(false, Some("m0")), "m0", "a2")
                },
                settled("b", on_node("a"), "a1", "b1"),
            ],
            vec![plan(
                "b",
                Some("a"),
                RestackCause::BaseAmended,
                "a1",
                ("a2", &branch("a")),
            )],
        ),
    ];

    // Act and Assert
    assert_plans(cases);
}

#[test]
fn a_merged_node_base_moves_the_branch_onto_where_it_merged() {
    // Arrange
    let cases = vec![
        (
            "a merged base moves the branch onto the fetched tip it merged into",
            vec![settled(
                "b",
                on_merged_node("a", "main", Some("m1")),
                "a1",
                "b1",
            )],
            vec![plan(
                "b",
                Some("a"),
                RestackCause::BaseMerged,
                "a1",
                ("m1", "main"),
            )],
        ),
        (
            "a merged base whose fetched tip is the base commit moves nothing",
            vec![settled(
                "b",
                on_merged_node("a", "main", Some("a1")),
                "a1",
                "b1",
            )],
            vec![],
        ),
        (
            "a merged base not fetched yet moves nothing",
            vec![settled("b", on_merged_node("a", "main", None), "a1", "b1")],
            vec![],
        ),
        (
            "a merged base listed as a plain node base moves nothing",
            vec![
                merged("a", on_main(false, Some("m0")), "main", Some("m1")),
                settled("b", on_node("a"), "a1", "b1"),
            ],
            vec![],
        ),
        (
            "a merged base whose base is another node moves onto that node's branch",
            vec![
                settled("a", on_main(false, Some("m0")), "m0", "a1"),
                settled(
                    "c",
                    on_merged_node("b", &branch("a"), Some("a3")),
                    "b1",
                    "c1",
                ),
            ],
            vec![plan(
                "c",
                Some("b"),
                RestackCause::BaseMerged,
                "b1",
                ("a3", &branch("a")),
            )],
        ),
    ];

    // Act and Assert
    assert_plans(cases);
}

#[test]
fn only_a_reported_conflict_moves_a_trunk_based_branch() {
    // Arrange
    let cases = vec![
        (
            "a forge-reported conflict moves the branch onto the trunk's remote tip",
            vec![settled("a", on_main(true, Some("m1")), "m0", "a1")],
            vec![plan(
                "a",
                None,
                RestackCause::TrunkConflict,
                "m0",
                ("m1", "main"),
            )],
        ),
        (
            "a branch only behind the trunk moves nothing",
            vec![settled("a", on_main(false, Some("m1")), "m0", "a1")],
            vec![],
        ),
        (
            "a conflict with a trunk not on the remote moves nothing",
            vec![settled("a", on_main(true, None), "m0", "a1")],
            vec![],
        ),
        (
            "a conflict with a trunk whose tip is the base moves nothing",
            vec![settled("a", on_main(true, Some("m0")), "m0", "a1")],
            vec![],
        ),
    ];

    // Act and Assert
    assert_plans(cases);
}

#[test]
fn restacks_go_bottom_up() {
    // Arrange
    let amended_a = settled("a", on_main(false, Some("m0")), "m0", "a2");
    let cases = vec![
        (
            "a chain of three moves only its lowest moving branch",
            vec![
                settled("a", on_main(true, Some("m1")), "m0", "a1"),
                settled("b", on_node("a"), "a0", "b2"),
                settled("c", on_node("b"), "b1", "c1"),
            ],
            vec![plan(
                "a",
                None,
                RestackCause::TrunkConflict,
                "m0",
                ("m1", "main"),
            )],
        ),
        (
            "a chain of three moves its middle once the bottom pushed",
            vec![
                settled("a", on_main(false, Some("m1")), "m1", "a1"),
                settled("b", on_node("a"), "a0", "b2"),
                settled("c", on_node("b"), "b1", "c1"),
            ],
            vec![plan(
                "b",
                Some("a"),
                RestackCause::BaseAmended,
                "a0",
                ("a1", &branch("a")),
            )],
        ),
        (
            "a node listed before its base waits for a later plan",
            vec![settled("b", on_node("a"), "a1", "b1"), amended_a.clone()],
            vec![],
        ),
        (
            "a node whose base is not listed moves nothing",
            vec![settled("b", on_node("x"), "a1", "b1")],
            vec![],
        ),
        (
            "a base with a stored restack holds everything above it",
            vec![
                RestackFacts {
                    is_restacking: true,
                    ..amended_a.clone()
                },
                settled("b", on_node("a"), "a1", "b2"),
                settled("c", on_node("b"), "b1", "c1"),
            ],
            vec![],
        ),
        (
            "a worktree listed again counts once",
            vec![
                amended_a,
                settled("b", on_node("a"), "a1", "b1"),
                settled("b", on_node("a"), "a1", "b1"),
            ],
            vec![plan(
                "b",
                Some("a"),
                RestackCause::BaseAmended,
                "a1",
                ("a2", &branch("a")),
            )],
        ),
    ];

    // Act and Assert
    assert_plans(cases);
}

#[test]
fn plans_come_in_the_given_order() {
    // Arrange
    let facts = vec![
        settled("a", on_main(false, Some("m0")), "m0", "a2"),
        settled("c", on_node("a"), "a1", "c1"),
        settled("b", on_node("a"), "a1", "b1"),
    ];

    // Act
    let plans = plan_restacks(&facts);

    // Assert
    let onto = ("a2", branch("a"));
    assert_eq!(
        plans,
        vec![
            plan(
                "c",
                Some("a"),
                RestackCause::BaseAmended,
                "a1",
                (onto.0, &onto.1)
            ),
            plan(
                "b",
                Some("a"),
                RestackCause::BaseAmended,
                "a1",
                (onto.0, &onto.1)
            ),
        ]
    );
}

#[test]
fn unsettled_branches_never_move() {
    // Arrange
    let conflicted = settled("a", on_main(true, Some("m1")), "m0", "a1");
    let cases: Vec<(&str, RestackFacts)> = vec![
        (
            "a node runs there",
            RestackFacts {
                is_node_running: true,
                ..conflicted.clone()
            },
        ),
        (
            "the worktree is dirty",
            RestackFacts {
                is_dirty: true,
                ..conflicted.clone()
            },
        ),
        (
            "a restack is stored",
            RestackFacts {
                is_restacking: true,
                ..conflicted.clone()
            },
        ),
        (
            "a user's local commit is not pushed",
            RestackFacts {
                local_head: "a2".into(),
                ..conflicted.clone()
            },
        ),
        (
            "nothing was pushed",
            RestackFacts {
                pushed_commit: None,
                ..conflicted
            },
        ),
        (
            "its own pull request merged",
            merged("a", on_main(true, Some("m1")), "main", Some("m1")),
        ),
    ];

    for (name, facts) in cases {
        // Act
        let plans = plan_restacks(&[facts]);

        // Assert
        assert_eq!(plans, vec![], "{name}");
    }
}

/// A restack begun on the head `h0` whose branch now holds `head`, reaching
/// the onto commit when `head_reaches_onto`, with a rebase under way when
/// `is_rebase_in_progress`.
fn recovery(
    head: &str,
    head_reaches_onto: bool,
    is_rebase_in_progress: bool,
) -> RestackRecoveryFacts {
    RestackRecoveryFacts {
        from_commit: "h0".into(),
        head_reaches_onto,
        is_rebase_in_progress,
        local_head: head.into(),
    }
}

#[test]
fn an_interrupted_restack_finishes_is_abandoned_or_is_stuck() {
    // Arrange
    let cases = [
        (
            "a rebase under way is abandoned",
            recovery("h1", false, true),
            RestackRecovery::Abandon,
        ),
        (
            "a stopped rebase on the new base is still abandoned",
            recovery("h1", true, true),
            RestackRecovery::Abandon,
        ),
        (
            "a completed rebase finishes",
            recovery("h1", true, false),
            RestackRecovery::Finish,
        ),
        (
            "an old head that already reaches the new base finishes",
            recovery("h0", true, false),
            RestackRecovery::Finish,
        ),
        (
            "a rebase that never started is abandoned",
            recovery("h0", false, false),
            RestackRecovery::Abandon,
        ),
        (
            "a head moved elsewhere is stuck",
            recovery("h9", false, false),
            RestackRecovery::Stuck,
        ),
    ];

    for (name, facts, expected) in cases {
        // Act
        let outcome = recover_restack(&facts);

        // Assert
        assert_eq!(outcome, expected, "{name}");
    }
}

#[test]
fn a_conflict_key_names_its_onto_commit() {
    // Arrange
    let onto = "c".repeat(40);

    // Act
    let key = restack_conflict_key(&onto);

    // Assert
    assert_eq!(key, format!("restack-conflict:{onto}"));
    assert!(key.starts_with(RESTACK_CONFLICT_KEY_PREFIX));
}

#[test]
fn a_retarget_key_names_the_commit_the_worktree_was_moved_onto() {
    // Arrange
    let base = "d".repeat(40);

    // Act
    let key = retargeted_key(&base);

    // Assert
    assert_eq!(key, format!("retargeted:{base}"));
    assert!(key.starts_with(RETARGETED_KEY_PREFIX));
}

#[test]
fn the_wordings_name_the_node_the_base_and_the_files() {
    // Act
    let one = restack_conflict_wording("ui", "main", 1);
    let two = restack_conflict_wording("ui", "wt/api", 2);
    let stuck = restack_stuck_wording("ui", "main");

    // Assert
    assert_eq!(
        one,
        "Could not rebase node \"ui\" onto main: it conflicts in 1 file. Its pull request is left \
         as it is."
    );
    assert_eq!(
        two,
        "Could not rebase node \"ui\" onto wt/api: it conflicts in 2 files. Its pull request is \
         left as it is."
    );
    assert_eq!(
        stuck,
        "Could not finish rebasing node \"ui\" onto main: its branch holds neither its old commit \
         nor one on the new base. Its worktree is kept until the branch is back on one of them."
    );
}
