//! Every step of publishing a node worktree, as table tests: the record
//! against the local head, each push outcome, each remote head after a
//! read, and the choice among a branch's pull requests.

use ag_forge::{
    ForgeComponent, ReviewRequestError, ReviewRequestHead, ReviewRequestState,
    ReviewRequestState as Found,
};

use super::{
    NodePredecessor, NodePublishProblem, NodePublishStep, NodePullRequestChoice,
    NodePullRequestNotice, NodePushNext, NodePushOutcome, NodeRemoteRead, NodeRemoteReadReason,
};
use crate::{
    ForgeKind, NodePullRequest, NodePullRequestState, NodePullRequestState as Record,
    TaskWorktreeId,
};

const LOCAL: &str = "1111111111111111111111111111111111111111";
const INTENT: &str = "2222222222222222222222222222222222222222";
const PUSHED: &str = "3333333333333333333333333333333333333333";
const OTHER: &str = "4444444444444444444444444444444444444444";
const PREV: &str = "5555555555555555555555555555555555555555";

/// A record of `generation` in `state` with its intent and pushed commit.
fn record(
    generation: u32,
    state: NodePullRequestState,
    intended: Option<&str>,
    pushed: Option<&str>,
) -> NodePullRequest {
    NodePullRequest {
        worktree: TaskWorktreeId {
            session_id: "s".into(),
            worktree_id: "w".into(),
        },
        generation,
        graph_id: "g".into(),
        node_id: "n".into(),
        state,
        problem: None,
        remote_name: "upstream".into(),
        head_branch: "wt/s-w".into(),
        base_branch: "main".into(),
        base_worktree: None,
        intended_commit: intended.map(str::to_string),
        pushed_commit: pushed.map(str::to_string),
        display_id: None,
        forge_kind: None,
        web_url: None,
        title: None,
        status_summary: None,
        is_draft: true,
        stack_number: None,
        last_refreshed_at: None,
        created_at: 1,
        updated_at: 1,
    }
}

fn begin(generation: u32, previous_intent: Option<&str>) -> NodePublishStep {
    NodePublishStep::Begin {
        generation,
        previous_intent: previous_intent.map(str::to_string),
    }
}

fn resolve(intended: &str) -> NodePublishStep {
    NodePublishStep::ResolveIntent {
        intended: intended.to_string(),
    }
}

#[test]
fn each_row_of_the_publisher_order_gives_its_step() {
    // Arrange: the record against the local head LOCAL.
    let cases = [
        (None, begin(1, None)),
        (
            Some(record(1, Record::Merged, Some(LOCAL), Some(LOCAL))),
            NodePublishStep::Nothing,
        ),
        (
            Some(record(1, Record::Merged, Some(LOCAL), Some(PUSHED))),
            NodePublishStep::Nothing,
        ),
        (
            Some(record(1, Record::Closed, Some(PUSHED), Some(PUSHED))),
            begin(2, None),
        ),
        (
            Some(record(2, Record::Merged, Some(INTENT), Some(PUSHED))),
            begin(3, None),
        ),
        (
            Some(record(1, Record::Publishing, Some(INTENT), None)),
            resolve(INTENT),
        ),
        (
            Some(record(2, Record::Publishing, Some(INTENT), Some(PUSHED))),
            resolve(INTENT),
        ),
        (
            Some(record(1, Record::Pushed, Some(INTENT), Some(PUSHED))),
            resolve(INTENT),
        ),
        (
            Some(record(1, Record::Open, Some(INTENT), Some(PUSHED))),
            resolve(INTENT),
        ),
        (
            Some(record(1, Record::Pushed, Some(LOCAL), Some(LOCAL))),
            NodePublishStep::FindPullRequest,
        ),
        (
            Some(record(1, Record::Open, Some(LOCAL), Some(LOCAL))),
            NodePublishStep::Nothing,
        ),
        (
            Some(record(1, Record::Pushed, Some(PUSHED), Some(PUSHED))),
            begin(1, Some(PUSHED)),
        ),
        (
            Some(record(3, Record::Open, Some(PUSHED), Some(PUSHED))),
            NodePublishStep::RefreshPullRequest,
        ),
        (
            Some(record(1, Record::Pushed, None, Some(PUSHED))),
            NodePublishStep::Nothing,
        ),
    ];

    for (record, expected) in cases {
        // Act
        let step = NodePublishStep::next(record.as_ref(), LOCAL);

        // Assert
        assert_eq!(step, expected, "{record:?}");
    }
}

#[test]
fn an_unresolved_intent_is_never_replaced() {
    // Arrange: whatever the local head, an intent that differs from the
    // pushed commit is resolved against the remote first.
    for local_head in [LOCAL, INTENT, PUSHED] {
        let record = record(1, Record::Open, Some(INTENT), Some(PUSHED));

        // Act
        let step = NodePublishStep::next(Some(&record), local_head);

        // Assert
        assert_eq!(step, resolve(INTENT), "{local_head}");
    }
}

#[test]
fn an_open_record_is_refreshed_before_a_new_commit_is_pushed_to_it() {
    // Arrange: the record is open on PUSHED and the node moved to LOCAL.
    let open = record(1, Record::Open, Some(PUSHED), Some(PUSHED));
    let cases = [
        (Found::Open, begin(1, Some(PUSHED))),
        (Found::Merged, NodePublishStep::Nothing),
        (Found::Closed, NodePublishStep::Nothing),
    ];

    for (state, expected) in cases {
        // Act
        let step = NodePublishStep::after_refresh(&open, LOCAL, state);

        // Assert
        assert_eq!(step, expected, "{state:?}");
    }
    let finished = record(1, Record::Closed, Some(PUSHED), Some(PUSHED));
    assert_eq!(
        NodePublishStep::next(Some(&finished), LOCAL),
        begin(2, None),
        "once recorded finished, the next generation begins"
    );
    assert_eq!(
        NodePublishStep::after_refresh(&open, PUSHED, Found::Open),
        NodePublishStep::Nothing
    );
}

#[test]
fn each_push_outcome_gives_its_next_step() {
    // Arrange
    let cases = [
        (NodePushOutcome::Pushed, NodePushNext::RecordPushed),
        (NodePushOutcome::AlreadyThere, NodePushNext::RecordPushed),
        (
            NodePushOutcome::LeaseRefused,
            NodePushNext::ReadRemote(NodeRemoteReadReason::LeaseRefused { retried: false }),
        ),
        (
            NodePushOutcome::Failed {
                needs_sign_in: true,
            },
            NodePushNext::ReadRemote(NodeRemoteReadReason::PushFailed {
                needs_sign_in: true,
            }),
        ),
        (
            NodePushOutcome::Rejected,
            NodePushNext::Stop(NodePublishProblem::RemoteRejected),
        ),
    ];

    for (outcome, expected) in cases {
        // Act, Assert
        assert_eq!(NodePushNext::after_push(outcome), expected, "{outcome:?}");
    }
}

/// A read of the remote holding `remote_head` while publishing `INTENT`
/// under a lease on `PUSHED`, for `reason`.
fn read(
    remote_head: Option<&'static str>,
    reason: NodeRemoteReadReason,
) -> NodeRemoteRead<'static> {
    NodeRemoteRead {
        expected: Some(PUSHED),
        intent_present: true,
        intended: INTENT,
        predecessor: None,
        reason,
        remote_head,
    }
}

fn push(expected: Option<&str>) -> NodePushNext {
    NodePushNext::Push {
        expected: expected.map(str::to_string),
    }
}

const BEFORE: NodeRemoteReadReason = NodeRemoteReadReason::BeforePush;
const REFUSED: NodeRemoteReadReason = NodeRemoteReadReason::LeaseRefused { retried: false };
const RETRIED: NodeRemoteReadReason = NodeRemoteReadReason::LeaseRefused { retried: true };

const fn failed(needs_sign_in: bool) -> NodeRemoteReadReason {
    NodeRemoteReadReason::PushFailed { needs_sign_in }
}

#[test]
fn a_remote_read_resolves_an_intent_before_or_after_a_push() {
    // Arrange
    let foreign = NodePushNext::Stop(NodePublishProblem::ForeignRemoteBranch);
    let cases = [
        (read(Some(INTENT), BEFORE), NodePushNext::RecordPushed),
        (read(Some(PUSHED), BEFORE), push(Some(PUSHED))),
        (read(None, BEFORE), push(Some(PUSHED))),
        (
            NodeRemoteRead {
                expected: None,
                ..read(None, BEFORE)
            },
            push(None),
        ),
        (
            NodeRemoteRead {
                intent_present: false,
                ..read(Some(PUSHED), BEFORE)
            },
            NodePushNext::ReplaceIntent,
        ),
        (
            NodeRemoteRead {
                intent_present: false,
                ..read(Some(INTENT), BEFORE)
            },
            NodePushNext::RecordPushed,
        ),
        (read(Some(INTENT), REFUSED), NodePushNext::RecordPushed),
        (read(None, REFUSED), push(None)),
        (read(Some(PUSHED), REFUSED), push(Some(PUSHED))),
        (read(Some(OTHER), REFUSED), foreign.clone()),
        (read(None, RETRIED), foreign),
        (read(Some(INTENT), RETRIED), NodePushNext::RecordPushed),
        (read(Some(INTENT), failed(true)), NodePushNext::RecordPushed),
        (
            read(Some(PUSHED), failed(true)),
            NodePushNext::Stop(NodePublishProblem::SignInNeeded),
        ),
        (
            read(None, failed(false)),
            NodePushNext::Stop(NodePublishProblem::PushFailed),
        ),
    ];

    for (read, expected) in cases {
        // Act, Assert
        assert_eq!(NodePushNext::after_remote_read(read), expected, "{read:?}");
    }
}

#[test]
fn a_next_generation_takes_its_predecessors_unresolved_intent_only_until_it_pushed() {
    // Arrange: generation 1 finished while its re-push of PREV was
    // unresolved over its pushed PUSHED; generation 2 publishes LOCAL.
    let predecessor = Some(NodePredecessor {
        intended: PREV,
        pushed: Some(PUSHED),
    });
    let refused = |expected, remote_head| NodeRemoteRead {
        expected,
        intent_present: true,
        intended: LOCAL,
        predecessor,
        reason: REFUSED,
        remote_head,
    };
    let foreign = NodePushNext::Stop(NodePublishProblem::ForeignRemoteBranch);
    let cases = [
        (refused(Some(PUSHED), Some(PREV)), push(Some(PREV))),
        (refused(Some(PUSHED), Some(PUSHED)), push(Some(PUSHED))),
        (refused(Some(PUSHED), Some(OTHER)), foreign.clone()),
        (refused(Some(PUSHED), None), push(None)),
        (refused(Some(PUSHED), Some(&PREV[..12])), foreign.clone()),
        // Generation 2 recorded its own push of OTHER; a reset to PREV is
        // someone else's now.
        (refused(Some(OTHER), Some(PREV)), foreign),
    ];

    for (read, expected) in cases {
        // Act, Assert
        assert_eq!(NodePushNext::after_remote_read(read), expected, "{read:?}");
    }
}

/// A pull request `display_id` of the branch in `state` into `target`.
fn found(display_id: &str, state: ReviewRequestState, target: &str) -> ReviewRequestHead {
    ReviewRequestHead {
        display_id: display_id.to_string(),
        head_commit: LOCAL.to_string(),
        is_draft: true,
        state,
        target_branch: target.to_string(),
        title: "t".to_string(),
        web_url: format!("https://forge.example/r/{}", &display_id[1..]),
    }
}

#[test]
fn the_pull_request_of_this_generation_is_adopted_recorded_or_created() {
    // Arrange: newest first, into `main` unless named, with an earlier
    // generation's #12.
    let earlier = vec!["#12".to_string()];
    let cases = [
        (
            vec![found("#12", Found::Merged, "main")],
            NodePullRequestChoice::Create,
        ),
        (
            vec![found("#12", Found::Open, "main")],
            NodePullRequestChoice::Adopt(found("#12", Found::Open, "main")),
        ),
        (
            vec![
                found("#14", Found::Closed, "main"),
                found("#13", Found::Open, "main"),
                found("#12", Found::Merged, "main"),
            ],
            NodePullRequestChoice::Adopt(found("#13", Found::Open, "main")),
        ),
        (
            vec![
                found("#14", Found::Closed, "main"),
                found("#12", Found::Merged, "main"),
            ],
            NodePullRequestChoice::Finished(found("#14", Found::Closed, "main")),
        ),
        (
            vec![
                found("#16", Found::Open, "release"),
                found("#15", Found::Open, "main"),
            ],
            NodePullRequestChoice::Adopt(found("#15", Found::Open, "main")),
        ),
        (
            vec![found("#16", Found::Open, "release")],
            NodePullRequestChoice::Create,
        ),
        (
            vec![found("#17", Found::Merged, "release")],
            NodePullRequestChoice::Create,
        ),
        (Vec::new(), NodePullRequestChoice::Create),
    ];

    for (pull_requests, expected) in cases {
        // Act
        let choice = NodePullRequestChoice::choose(&pull_requests, "main", &earlier);

        // Assert
        assert_eq!(choice, expected, "{pull_requests:?}");
    }
}

#[test]
fn every_problem_is_worded_briefly_by_the_host_and_names_no_forge() {
    // Arrange
    let problems = [
        NodePublishProblem::RemoteNotConfigured,
        NodePublishProblem::RemoteNotRecorded,
        NodePublishProblem::RemoteNotConfirmed,
        NodePublishProblem::PushUrlDiffers,
        NodePublishProblem::SeveralUrls,
        NodePublishProblem::Mirror,
        NodePublishProblem::RemoteHelper,
        NodePublishProblem::UnsafeAddress,
        NodePublishProblem::RemoteRejected,
        NodePublishProblem::BaseCommitNotOnRemote,
        NodePublishProblem::ForeignRemoteBranch,
        NodePublishProblem::RemoteReadFailed,
        NodePublishProblem::SignInNeeded,
        NodePublishProblem::PushFailed,
        NodePublishProblem::ForgeCallFailed,
        NodePublishProblem::ForgeCliMissing,
        NodePublishProblem::ForgeVersion,
        NodePublishProblem::UsesGitLfs,
        NodePublishProblem::LostStoreRace,
    ];

    // Act
    let mut wordings = problems.map(|problem| problem.wording("upstream")).to_vec();

    // Assert
    for wording in &wordings {
        assert!(
            !wording.is_empty() && wording.chars().count() <= 300,
            "{wording}"
        );
        for forge_word in ["GitHub", "GitLab", "gh ", "glab", "#", "/pull/", "origin"] {
            assert!(!wording.contains(forge_word), "{wording}");
        }
    }
    assert!(
        problems[..4]
            .iter()
            .all(|problem| problem.wording("upstream").contains("`upstream`"))
    );
    wordings.sort_unstable();
    wordings.dedup();
    assert_eq!(
        wordings.len(),
        problems.len(),
        "each problem has its own wording"
    );
}

#[test]
fn a_forge_error_gives_its_problem_without_what_the_forge_said() {
    // Arrange
    let errors = [
        ReviewRequestError::AuthenticationRequired {
            detail: Some("HTTP 401".into()),
            forge_kind: ForgeKind::GitHub,
            host: "github.com".into(),
        },
        ReviewRequestError::CliNotInstalled {
            forge_kind: ForgeKind::GitLab,
        },
        ReviewRequestError::HostResolutionFailed {
            forge_kind: ForgeKind::GitHub,
            host: "github.com".into(),
        },
        ReviewRequestError::UnsupportedRemote {
            repo_url: "https://example.com/r.git".into(),
        },
        ReviewRequestError::UnsupportedVersion {
            forge_kind: ForgeKind::GitLab,
            component: ForgeComponent::Cli,
            found: Some("1.0.0".into()),
            needed: "1.133.0".into(),
        },
        ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: "a pull request already exists".into(),
        },
    ];

    // Act
    let problems = errors.each_ref().map(NodePublishProblem::of_forge_error);

    // Assert
    assert_eq!(
        problems,
        [
            NodePublishProblem::SignInNeeded,
            NodePublishProblem::ForgeCliMissing,
            NodePublishProblem::ForgeCallFailed,
            NodePublishProblem::ForgeCallFailed,
            NodePublishProblem::ForgeVersion,
            NodePublishProblem::ForgeCallFailed,
        ]
    );
}

#[test]
fn a_records_notice_needs_its_display_id_and_forge() {
    // Arrange
    let pushed = record(1, Record::Pushed, Some(PUSHED), Some(PUSHED));
    let open = NodePullRequest {
        display_id: Some("!3".into()),
        forge_kind: Some(ForgeKind::GitLab),
        is_draft: false,
        ..pushed.clone()
    };

    // Act
    let notices = [
        NodePullRequestNotice::of_record(&pushed),
        NodePullRequestNotice::of_record(&open),
    ];

    // Assert
    assert_eq!(
        notices,
        [
            None,
            Some(NodePullRequestNotice {
                display_id: "!3",
                forge: ForgeKind::GitLab,
                is_draft: false,
                node: "n",
            })
        ]
    );
}

#[test]
fn each_notice_prints_the_stored_display_id_with_its_forges_noun() {
    // Arrange
    let notice = |display_id, forge, is_draft| NodePullRequestNotice {
        display_id,
        forge,
        is_draft,
        node: "api",
    };
    let github = notice("#12", ForgeKind::GitHub, true);
    let gitlab = notice("!12", ForgeKind::GitLab, true);
    let ready_github = notice("#12", ForgeKind::GitHub, false);
    let ready_gitlab = notice("!12", ForgeKind::GitLab, false);

    // Act
    let texts = [
        github.opened("main", "https://github.com/o/r/pull/12"),
        gitlab.opened("main", "https://gitlab.com/g/p/-/merge_requests/12"),
        github.found("https://github.com/o/r/pull/12"),
        gitlab.found("https://gitlab.com/g/p/-/merge_requests/12"),
        github.pushed_again(),
        ready_gitlab.pushed_again(),
        github.finished(true),
        github.finished(false),
        ready_github.finished(true),
        ready_gitlab.finished(false),
        github.worktree_removed(),
        ready_gitlab.worktree_removed(),
        NodePullRequestNotice::not_published("api", "pushing its branch failed"),
        github.rebased_after_merge("ui", "main"),
        ready_gitlab.rebased_after_merge("ui", "main"),
        github.retarget_failed("main"),
        ready_gitlab.retarget_failed("main"),
    ];

    // Assert
    assert_eq!(
        texts,
        [
            "Opened draft #12 for node \"api\" into main: https://github.com/o/r/pull/12",
            "Opened draft !12 for node \"api\" into main: \
             https://gitlab.com/g/p/-/merge_requests/12",
            "Found pull request #12 for node \"api\": https://github.com/o/r/pull/12",
            "Found merge request !12 for node \"api\": https://gitlab.com/g/p/-/merge_requests/12",
            "Pushed node \"api\" again to draft #12",
            "Pushed node \"api\" again to merge request !12",
            "Draft #12 for node \"api\" was merged",
            "Draft #12 for node \"api\" was closed and will not be reopened",
            "Pull request #12 for node \"api\" was merged",
            "Merge request !12 for node \"api\" was closed and will not be reopened",
            "Removed the worktree of node \"api\": draft #12 was merged",
            "Removed the worktree of node \"api\": merge request !12 was merged",
            "Node \"api\" was not published: pushing its branch failed",
            "Rebased node \"ui\" onto main after draft #12 merged",
            "Rebased node \"ui\" onto main after merge request !12 merged",
            "Could not change the base of draft #12 of node \"api\" to main: its branch was \
             rebased onto it, but the draft keeps its old base.",
            "Could not change the base of merge request !12 of node \"api\" to main: its branch \
             was rebased onto it, but the merge request keeps its old base.",
        ]
    );
}

#[test]
fn a_rejection_or_a_foreign_branch_holds_back_the_same_intent_and_nothing_else() {
    // Arrange
    let stored = |problem: &str, intended: &str| NodePullRequest {
        problem: Some(problem.to_string()),
        ..record(1, Record::Publishing, Some(intended), None)
    };
    let rejected = format!(
        "{}: protected branch",
        NodePublishProblem::RemoteRejected.wording("upstream")
    );
    let foreign = NodePublishProblem::ForeignRemoteBranch.wording("upstream");
    let failed = NodePublishProblem::PushFailed.wording("upstream");
    let cases = [
        (
            stored(&rejected, LOCAL),
            Some(NodePublishProblem::RemoteRejected),
        ),
        (
            stored(&foreign, LOCAL),
            Some(NodePublishProblem::ForeignRemoteBranch),
        ),
        (stored(&rejected, INTENT), None),
        (stored(&failed, LOCAL), None),
        (record(1, Record::Publishing, Some(LOCAL), None), None),
    ];

    for (record, expected) in cases {
        // Act
        let holding = NodePublishProblem::holding_push(&record, LOCAL);

        // Assert
        assert_eq!(holding, expected, "{:?}", record.problem);
    }
}
