//! Every step of publishing a node worktree, as table tests: the record
//! against the local head, each push outcome, each remote head after a
//! read, and the choice among a branch's pull requests.

use ag_forge::{ReviewRequestHead, ReviewRequestState, ReviewRequestState as Found};

use super::{
    NodePublishProblem, NodePublishStep, NodePullRequestChoice, NodePushNext, NodePushOutcome,
    NodeRemoteRead, NodeRemoteRefusal, after_push, after_remote_read, choose_pull_request,
    next_publish_step,
};
use crate::{
    NodePullRequest, NodePullRequestState, NodePullRequestState as Record, TaskWorktreeId,
};

const LOCAL: &str = "1111111111111111111111111111111111111111";
const INTENT: &str = "2222222222222222222222222222222222222222";
const PUSHED: &str = "3333333333333333333333333333333333333333";
const OTHER: &str = "4444444444444444444444444444444444444444";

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
        remote_name: "origin".into(),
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
            begin(3, Some(PUSHED)),
        ),
        (
            Some(record(1, Record::Pushed, None, Some(PUSHED))),
            NodePublishStep::Nothing,
        ),
    ];

    for (record, expected) in cases {
        // Act
        let step = next_publish_step(record.as_ref(), LOCAL);

        // Assert
        assert_eq!(step, expected, "{record:?}");
    }
}

#[test]
fn an_unresolved_intent_is_never_replaced() {
    // Arrange: whatever the local head, an intent that differs from the
    // pushed commit is resolved against the remote first.
    for local_head in [LOCAL, INTENT, PUSHED] {
        let record = record(1, NodePullRequestState::Open, Some(INTENT), Some(PUSHED));

        // Act
        let step = next_publish_step(Some(&record), local_head);

        // Assert
        assert_eq!(step, resolve(INTENT), "{local_head}");
    }
}

#[test]
fn each_push_outcome_gives_its_next_step() {
    // Arrange
    let cases = [
        (NodePushOutcome::Pushed, NodePushNext::RecordPushed),
        (NodePushOutcome::AlreadyThere, NodePushNext::RecordPushed),
        (NodePushOutcome::LeaseRefused, NodePushNext::ReadRemote),
        (
            NodePushOutcome::Failed {
                needs_sign_in: true,
            },
            NodePushNext::ReadRemote,
        ),
        (
            NodePushOutcome::RemoteRefused(NodeRemoteRefusal::NotConfigured),
            NodePushNext::Stop(NodePublishProblem::RemoteNotConfigured),
        ),
        (
            NodePushOutcome::RemoteRefused(NodeRemoteRefusal::PushUrlDiffers),
            NodePushNext::Stop(NodePublishProblem::PushUrlDiffers),
        ),
        (
            NodePushOutcome::RemoteRefused(NodeRemoteRefusal::SeveralUrls),
            NodePushNext::Stop(NodePublishProblem::SeveralUrls),
        ),
        (
            NodePushOutcome::RemoteRefused(NodeRemoteRefusal::Mirror),
            NodePushNext::Stop(NodePublishProblem::Mirror),
        ),
    ];

    for (outcome, expected) in cases {
        // Act, Assert
        assert_eq!(after_push(outcome), expected, "{outcome:?}");
    }
}

/// A read of the remote holding `remote_head` while publishing `INTENT` under a
/// lease on `PUSHED`, after `after`.
fn read(
    remote_head: Option<&'static str>,
    after: Option<NodePushOutcome>,
) -> NodeRemoteRead<'static> {
    NodeRemoteRead {
        intended: INTENT,
        expected: Some(PUSHED),
        previous_intended: None,
        remote_head,
        after,
        already_retried: false,
    }
}

fn push(expected: Option<&str>) -> NodePushNext {
    NodePushNext::Push {
        expected: expected.map(str::to_string),
    }
}

#[test]
fn a_remote_read_resolves_an_intent_before_or_after_a_push() {
    // Arrange
    let refused = Some(NodePushOutcome::LeaseRefused);
    let failed = |needs_sign_in| Some(NodePushOutcome::Failed { needs_sign_in });
    let cases = [
        (read(Some(INTENT), None), NodePushNext::RecordPushed),
        (read(Some(PUSHED), None), push(Some(PUSHED))),
        (read(None, None), push(Some(PUSHED))),
        (read(Some(INTENT), refused), NodePushNext::RecordPushed),
        (read(None, refused), push(None)),
        (read(Some(PUSHED), refused), push(Some(PUSHED))),
        (
            read(Some(OTHER), refused),
            NodePushNext::Stop(NodePublishProblem::ForeignRemoteBranch),
        ),
        (
            NodeRemoteRead {
                already_retried: true,
                ..read(None, refused)
            },
            NodePushNext::Stop(NodePublishProblem::ForeignRemoteBranch),
        ),
        (read(Some(INTENT), failed(true)), NodePushNext::RecordPushed),
        (
            read(Some(PUSHED), failed(true)),
            NodePushNext::Stop(NodePublishProblem::SignInNeeded),
        ),
        (
            read(None, failed(false)),
            NodePushNext::Stop(NodePublishProblem::PushFailed),
        ),
        (
            NodeRemoteRead {
                expected: None,
                ..read(None, None)
            },
            push(None),
        ),
    ];

    for (read, expected) in cases {
        // Act, Assert
        assert_eq!(after_remote_read(read), expected, "{read:?}");
    }
}

#[test]
fn a_next_generation_takes_its_finished_predecessors_unresolved_intent_as_its_own() {
    // Arrange: generation 1 finished while its re-push of PREV was
    // unresolved over its pushed PUSHED; generation 2 publishes LOCAL under the
    // lease on PUSHED, which was refused.
    const PREV: &str = "5555555555555555555555555555555555555555";
    let refused = |remote_head| NodeRemoteRead {
        intended: LOCAL,
        expected: Some(PUSHED),
        previous_intended: Some(PREV),
        remote_head,
        after: Some(NodePushOutcome::LeaseRefused),
        already_retried: false,
    };
    let prefix = &PREV[..12];
    let cases = [
        (refused(Some(PREV)), push(Some(PREV))),
        (refused(Some(PUSHED)), push(Some(PUSHED))),
        (
            refused(Some(OTHER)),
            NodePushNext::Stop(NodePublishProblem::ForeignRemoteBranch),
        ),
        (refused(None), push(None)),
        (
            refused(Some(prefix)),
            NodePushNext::Stop(NodePublishProblem::ForeignRemoteBranch),
        ),
    ];

    for (read, expected) in cases {
        // Act, Assert
        assert_eq!(after_remote_read(read), expected, "{read:?}");
    }
}

/// A pull request `display_id` of the branch in `state`.
fn found(display_id: &str, state: ReviewRequestState) -> ReviewRequestHead {
    ReviewRequestHead {
        display_id: display_id.to_string(),
        head_commit: LOCAL.to_string(),
        is_draft: true,
        state,
        target_branch: "main".to_string(),
        title: "t".to_string(),
        web_url: format!("https://github.com/o/r/pull/{}", &display_id[1..]),
    }
}

#[test]
fn the_pull_request_of_this_generation_is_adopted_recorded_or_created() {
    // Arrange: newest first, with an earlier generation's merged #12.
    let earlier = vec!["#12".to_string()];
    let cases = [
        (
            vec![found("#12", Found::Merged)],
            NodePullRequestChoice::Create,
        ),
        (
            vec![
                found("#14", Found::Closed),
                found("#13", Found::Open),
                found("#12", Found::Merged),
            ],
            NodePullRequestChoice::Adopt(found("#13", Found::Open)),
        ),
        (
            vec![found("#14", Found::Closed), found("#12", Found::Merged)],
            NodePullRequestChoice::Finished(found("#14", Found::Closed)),
        ),
        (
            vec![found("#15", Found::Merged), found("#14", Found::Closed)],
            NodePullRequestChoice::Finished(found("#15", Found::Merged)),
        ),
        (Vec::new(), NodePullRequestChoice::Create),
    ];

    for (pull_requests, expected) in cases {
        // Act
        let choice = choose_pull_request(&pull_requests, &earlier);

        // Assert
        assert_eq!(choice, expected, "{pull_requests:?}");
    }
}

#[test]
fn every_problem_is_worded_briefly_by_the_host() {
    // Arrange
    let problems = [
        NodePublishProblem::RemoteNotConfigured,
        NodePublishProblem::PushUrlDiffers,
        NodePublishProblem::SeveralUrls,
        NodePublishProblem::Mirror,
        NodePublishProblem::BaseBranchMissing,
        NodePublishProblem::BaseCommitNotOnRemote,
        NodePublishProblem::ForeignRemoteBranch,
        NodePublishProblem::SignInNeeded,
        NodePublishProblem::PushFailed,
        NodePublishProblem::ForgeCallFailed,
        NodePublishProblem::UsesGitLfs,
        NodePublishProblem::LostStoreRace,
    ];

    // Act
    let mut wordings = problems.map(NodePublishProblem::wording).to_vec();

    // Assert
    assert!(
        wordings
            .iter()
            .all(|wording| !wording.is_empty() && wording.chars().count() <= 300)
    );
    wordings.sort_unstable();
    wordings.dedup();
    assert_eq!(
        wordings.len(),
        problems.len(),
        "each problem has its own wording"
    );
}
