//! Node pull request states move only forward, a worktree is settled only
//! once its work is done, and readiness names the first condition missing.

use std::num::NonZeroU64;

use super::{
    CommitIdentity, NodePublishBase, NodePublishCheck, NodePublishConsent, NodePublishReadiness,
    NodePublishWait, NodePublishWorktree, NodePullRequestState, SessionNodePublish,
};
use crate::test_support::graph_node;
use crate::{
    EnvId, ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus, ForgeKind,
    GraphNodeProgress, GraphNodeStatus, NodePublishProblem, NodeRemoteRefusal, SessionId,
    TaskWorktreeId,
};

#[test]
fn states_move_only_forward_and_merged_or_closed_ones_stay() {
    // Arrange
    let states = [
        NodePullRequestState::Publishing,
        NodePullRequestState::Pushed,
        NodePullRequestState::Open,
        NodePullRequestState::Merged,
        NodePullRequestState::Closed,
    ];
    let allowed = [
        (
            NodePullRequestState::Publishing,
            NodePullRequestState::Publishing,
        ),
        (
            NodePullRequestState::Publishing,
            NodePullRequestState::Pushed,
        ),
        (NodePullRequestState::Pushed, NodePullRequestState::Pushed),
        (NodePullRequestState::Pushed, NodePullRequestState::Open),
        (NodePullRequestState::Pushed, NodePullRequestState::Merged),
        (NodePullRequestState::Pushed, NodePullRequestState::Closed),
        (NodePullRequestState::Open, NodePullRequestState::Open),
        (NodePullRequestState::Open, NodePullRequestState::Merged),
        (NodePullRequestState::Open, NodePullRequestState::Closed),
    ];

    for from in states {
        for to in states {
            // Act
            let may = from.may_become(to);

            // Assert
            assert_eq!(may, allowed.contains(&(from, to)), "{from:?} to {to:?}");
        }
    }
    assert_eq!(
        states.map(NodePullRequestState::is_final),
        [false, false, false, true, true]
    );
}

#[test]
fn a_forge_state_is_recorded_as_its_own() {
    // Arrange
    let reported = [
        ag_forge::ReviewRequestState::Open,
        ag_forge::ReviewRequestState::Merged,
        ag_forge::ReviewRequestState::Closed,
    ];

    // Act
    let recorded = reported.map(NodePullRequestState::of_forge);

    // Assert
    assert_eq!(
        recorded,
        [
            NodePullRequestState::Open,
            NodePullRequestState::Merged,
            NodePullRequestState::Closed,
        ]
    );
}

/// The worktree `w` of session `s`.
fn worktree() -> TaskWorktreeId {
    TaskWorktreeId {
        session_id: SessionId::from("s"),
        worktree_id: "w".into(),
    }
}

/// A graph with owner `api` in worktree `w`, its child `tests` there, and
/// `docs` elsewhere, with each node's status in `statuses`.
fn graph_with(statuses: &[(&str, GraphNodeStatus)]) -> (ExecutionGraph, ExecutionGraphProgress) {
    let env = EnvId::TaskWorktree(worktree());
    let mut api = graph_node("api", "s");
    api.env_id = env.clone();
    let mut tests = graph_node("tests", "s");
    tests.env_id = env;
    tests.parent_id = Some("api".into());
    let docs = graph_node("docs", "s");
    let graph = ExecutionGraph {
        id: "g".into(),
        nodes: vec![api, tests, docs],
        revision: NonZeroU64::MIN,
        session_id: SessionId::from("s"),
    };
    let progress = ExecutionGraphProgress {
        graph_id: "g".into(),
        nodes: statuses
            .iter()
            .map(|(node_id, status)| GraphNodeProgress {
                blocked: Vec::new(),
                executions: Vec::new(),
                last_error: None,
                node_id: (*node_id).into(),
                questions: Vec::new(),
                results: Vec::new(),
                status: *status,
            })
            .collect(),
        revision: NonZeroU64::MIN,
        session_id: SessionId::from("s"),
        status: ExecutionGraphStatus::Running,
    };

    (graph, progress)
}

#[test]
fn a_worktree_is_settled_once_its_owner_succeeded_and_nothing_still_works_there() {
    // Arrange: the child's status per case, with the owner succeeded and
    // `docs`, elsewhere, still running.
    let cases = [
        (GraphNodeStatus::Succeeded, true),
        (GraphNodeStatus::Failed, true),
        (GraphNodeStatus::Cancelled, true),
        (GraphNodeStatus::Withdrawn, true),
        (GraphNodeStatus::Pending, false),
        (GraphNodeStatus::AwaitingAnswers, false),
        (GraphNodeStatus::Queued, false),
        (GraphNodeStatus::Running, false),
    ];

    for (child, settled) in cases {
        let (graph, progress) = graph_with(&[
            ("api", GraphNodeStatus::Succeeded),
            ("tests", child),
            ("docs", GraphNodeStatus::Running),
        ]);

        // Act, Assert
        assert_eq!(
            graph.worktree_settled(&progress, &worktree()),
            settled,
            "{child:?}"
        );
    }
}

#[test]
fn a_worktree_whose_owner_did_not_succeed_or_that_no_node_uses_is_not_settled() {
    // Arrange
    let (graph, failed_owner) = graph_with(&[
        ("api", GraphNodeStatus::Failed),
        ("tests", GraphNodeStatus::Succeeded),
    ]);
    let (_, unknown_child) = graph_with(&[("api", GraphNodeStatus::Succeeded)]);
    let other = TaskWorktreeId {
        session_id: SessionId::from("s"),
        worktree_id: "unused".into(),
    };

    // Act, Assert
    assert!(!graph.worktree_settled(&failed_owner, &worktree()));
    assert!(
        !graph.worktree_settled(&unknown_child, &worktree()),
        "a node missing from progress holds it up"
    );
    assert!(!graph.worktree_settled(&failed_owner, &other));
}

/// What a host reads for one worktree whose remote Git pushes to.
#[derive(Clone, Debug)]
struct NodePublishFacts {
    consent: NodePublishConsent,
    forge: Option<ForgeKind>,
    worktree: NodePublishWorktree,
    base: NodePublishBase,
}

/// Facts under which a worktree on trunk is ready.
fn ready() -> NodePublishFacts {
    NodePublishFacts {
        consent: NodePublishConsent::Allowed,
        forge: Some(ForgeKind::GitHub),
        worktree: NodePublishWorktree::Publishable,
        base: NodePublishBase::Trunk,
    }
}

/// Runs the stages over `facts` as a host does, stopping at the first wait.
fn decide(facts: NodePublishFacts) -> NodePublishReadiness {
    let stages = NodePublishCheck::forge(facts.forge).and_then(|on_forge| {
        on_forge
            .remote(None)
            .expect("no refusal was given")
            .consent(facts.consent)
            .and_then(|consented| consented.worktree(facts.worktree))
    });

    match stages {
        Ok(checked) => checked.base(facts.base),
        Err(wait) => NodePublishReadiness::Wait(wait),
    }
}

/// Each worktree stage with the wait it holds a consented worktree in.
fn worktree_stages() -> Vec<(NodePublishWorktree, Option<NodePublishWait>)> {
    vec![
        (NodePublishWorktree::Publishable, None),
        (
            NodePublishWorktree::NotReady,
            Some(NodePublishWait::WorktreeNotReady),
        ),
        (
            NodePublishWorktree::StillWorking,
            Some(NodePublishWait::NodesStillWork),
        ),
        (
            NodePublishWorktree::Busy,
            Some(NodePublishWait::WorktreeBusy),
        ),
        (
            NodePublishWorktree::OtherRemote,
            Some(NodePublishWait::NotConsented),
        ),
        (
            NodePublishWorktree::Shallow,
            Some(NodePublishWait::ShallowHistory),
        ),
        (
            NodePublishWorktree::OtherRepository {
                found: "/elsewhere/.git".into(),
                expected: "/repo/.git".into(),
            },
            Some(NodePublishWait::OtherRepository {
                found: "/elsewhere/.git".into(),
                expected: "/repo/.git".into(),
            }),
        ),
        (
            NodePublishWorktree::LinkedObjects,
            Some(NodePublishWait::LinkedObjects),
        ),
        (
            NodePublishWorktree::LinkedObjectsInfo,
            Some(NodePublishWait::LinkedObjectsInfo),
        ),
        (
            NodePublishWorktree::ObjectAlternates,
            Some(NodePublishWait::ObjectAlternates),
        ),
        (
            NodePublishWorktree::HttpObjectAlternates,
            Some(NodePublishWait::HttpObjectAlternates),
        ),
        (
            NodePublishWorktree::TooManyCommits,
            Some(NodePublishWait::TooManyCommits),
        ),
        (
            NodePublishWorktree::CommitTooLarge,
            Some(NodePublishWait::CommitTooLarge),
        ),
        (
            NodePublishWorktree::ReachesBelowBase,
            Some(NodePublishWait::ReachesBelowBase),
        ),
        (
            NodePublishWorktree::Uncommitted,
            Some(NodePublishWait::Uncommitted),
        ),
        (
            NodePublishWorktree::OtherBranch,
            Some(NodePublishWait::OtherBranch),
        ),
        (
            NodePublishWorktree::NoCommits,
            Some(NodePublishWait::NothingToPublish),
        ),
        (
            NodePublishWorktree::UncleanCommitMessage,
            Some(NodePublishWait::UncleanCommitMessage),
        ),
        (
            NodePublishWorktree::OtherIdentity {
                commit: "1".repeat(40),
            },
            Some(NodePublishWait::OtherIdentity {
                commit: "1".repeat(40),
            }),
        ),
    ]
}

#[test]
fn readiness_checks_consent_before_the_worktree() {
    // Arrange: each worktree condition with consent, and consent missing
    // or declined, which comes first.
    let cases = worktree_stages();

    for (worktree, wait) in cases {
        let facts = NodePublishFacts {
            worktree: worktree.clone(),
            ..ready()
        };

        // Act
        let allowed = decide(facts.clone());
        let undecided = decide(NodePublishFacts {
            consent: NodePublishConsent::Undecided,
            ..facts.clone()
        });
        let declined = decide(NodePublishFacts {
            consent: NodePublishConsent::Declined,
            ..facts
        });

        // Assert
        assert_eq!(
            allowed,
            wait.map_or(NodePublishReadiness::Ready, NodePublishReadiness::Wait),
            "{worktree:?}"
        );
        assert_eq!(
            undecided,
            NodePublishReadiness::Wait(NodePublishWait::AwaitingConsent)
        );
        assert_eq!(
            declined,
            NodePublishReadiness::Wait(NodePublishWait::Declined)
        );
    }
}

#[test]
fn readiness_checks_the_base_after_the_worktree() {
    // Arrange
    let dependency = |state, on_pushed_commit| NodePublishBase::Dependency {
        state,
        on_pushed_commit,
    };
    let cases = [
        (NodePublishBase::Trunk, None),
        (
            NodePublishBase::SessionBranch {
                published: false,
                holds_base: true,
            },
            Some(NodePublishWait::SessionNotPublished),
        ),
        (
            NodePublishBase::SessionBranch {
                published: true,
                holds_base: true,
            },
            None,
        ),
        (dependency(None, false), Some(NodePublishWait::BaseNotOpen)),
        (
            dependency(Some(NodePullRequestState::Publishing), true),
            Some(NodePublishWait::BaseNotOpen),
        ),
        (
            dependency(Some(NodePullRequestState::Pushed), true),
            Some(NodePublishWait::BaseNotOpen),
        ),
        (
            NodePublishBase::SessionBranch {
                published: true,
                holds_base: false,
            },
            Some(NodePublishWait::SessionBaseNotPushed),
        ),
        (
            dependency(Some(NodePullRequestState::Merged), true),
            Some(NodePublishWait::NeedsRestack),
        ),
        (
            dependency(Some(NodePullRequestState::Merged), false),
            Some(NodePublishWait::NeedsRestack),
        ),
        (
            dependency(Some(NodePullRequestState::Closed), true),
            Some(NodePublishWait::BaseClosed),
        ),
        (
            dependency(Some(NodePullRequestState::Open), false),
            Some(NodePublishWait::NeedsRestack),
        ),
        (dependency(Some(NodePullRequestState::Open), true), None),
    ];

    for (base, wait) in cases {
        let facts = NodePublishFacts { base, ..ready() };

        // Act
        let readiness = decide(facts.clone());
        let still_working = decide(NodePublishFacts {
            worktree: NodePublishWorktree::StillWorking,
            ..facts
        });

        // Assert
        assert_eq!(
            readiness,
            wait.map_or(NodePublishReadiness::Ready, NodePublishReadiness::Wait),
            "{base:?}"
        );
        assert_eq!(
            still_working,
            NodePublishReadiness::Wait(NodePublishWait::NodesStillWork)
        );
    }
}

#[test]
fn every_wait_has_distinct_host_wording() {
    // Arrange
    let waits = [
        NodePublishWait::AwaitingConsent,
        NodePublishWait::Declined,
        NodePublishWait::NotConsented,
        NodePublishWait::ForgeNotSupported,
        NodePublishWait::WorktreeNotReady,
        NodePublishWait::NodesStillWork,
        NodePublishWait::Uncommitted,
        NodePublishWait::OtherBranch,
        NodePublishWait::NothingToPublish,
        NodePublishWait::SessionNotPublished,
        NodePublishWait::SessionBaseNotPushed,
        NodePublishWait::BaseNotOpen,
        NodePublishWait::BaseClosed,
        NodePublishWait::UncleanCommitMessage,
        NodePublishWait::ForeignUncleanCommit,
        NodePublishWait::UnrewordableCommitHistory,
        NodePublishWait::UncleanCommitUnderDependents,
        NodePublishWait::NeedsRestack,
        NodePublishWait::ReadFailed,
        NodePublishWait::WorktreeBusy,
        NodePublishWait::ShallowHistory,
        NodePublishWait::OtherRepository {
            found: "/elsewhere/.git".into(),
            expected: "/repo/.git".into(),
        },
        NodePublishWait::LinkedObjects,
        NodePublishWait::LinkedObjectsInfo,
        NodePublishWait::ObjectAlternates,
        NodePublishWait::HttpObjectAlternates,
        NodePublishWait::TooManyCommits,
        NodePublishWait::CommitTooLarge,
        NodePublishWait::ReachesBelowBase,
        NodePublishWait::BaseBranchAbsent,
        NodePublishWait::BaseTooFar,
        NodePublishWait::OtherIdentity {
            commit: "1".repeat(40),
        },
    ];

    // Act
    let mut wordings = waits
        .iter()
        .map(NodePublishWait::wording)
        .collect::<Vec<_>>();
    wordings.sort_unstable();
    wordings.dedup();

    // Assert
    assert_eq!(wordings.len(), waits.len());
}

#[test]
fn consent_covers_only_the_remote_and_repository_the_user_saw() {
    // Arrange
    let decision = |is_enabled| SessionNodePublish {
        session_id: SessionId::from("s"),
        remote_name: "origin".into(),
        repository_url: "https://github.com/owner/repo".into(),
        is_enabled,
        identity: Some(CommitIdentity {
            name: "Ann Writer".into(),
            email: "ann@example.com".into(),
        }),
        decided_at: 1,
    };
    let allowed = decision(true);
    let declined = decision(false);
    let nameless = SessionNodePublish {
        identity: None,
        ..decision(true)
    };
    let cases = [
        (
            Some(&nameless),
            "origin",
            "https://github.com/owner/repo",
            NodePublishConsent::Undecided,
        ),
        (
            None,
            "origin",
            "https://github.com/owner/repo",
            NodePublishConsent::Undecided,
        ),
        (
            Some(&declined),
            "origin",
            "https://github.com/owner/repo",
            NodePublishConsent::Declined,
        ),
        (
            Some(&allowed),
            "origin",
            "https://github.com/owner/repo",
            NodePublishConsent::Allowed,
        ),
        (
            Some(&allowed),
            "fork",
            "https://github.com/owner/repo",
            NodePublishConsent::OtherRemote,
        ),
        (
            Some(&allowed),
            "origin",
            "https://github.com/other/repo",
            NodePublishConsent::OtherRemote,
        ),
    ];

    for (decision, remote, repository, expected) in cases {
        // Act
        let consent = NodePublishConsent::of(decision, remote, repository);

        // Assert
        assert_eq!(consent, expected, "{remote} {repository}");
    }
    assert_eq!(
        decide(NodePublishFacts {
            consent: NodePublishConsent::OtherRemote,
            ..ready()
        }),
        NodePublishReadiness::Wait(NodePublishWait::NotConsented)
    );
}

#[test]
fn progress_of_another_revision_or_graph_settles_nothing() {
    // Arrange: an expansion appended a fixer at revision 2.
    let (graph, mut progress) = graph_with(&[
        ("api", GraphNodeStatus::Succeeded),
        ("tests", GraphNodeStatus::Succeeded),
    ]);
    let settled = graph.worktree_settled(&progress, &worktree());
    progress.revision = NonZeroU64::new(2).expect("revision");
    let other_revision = graph.worktree_settled(&progress, &worktree());
    progress.revision = NonZeroU64::MIN;
    progress.graph_id = "other".into();
    let other_graph = graph.worktree_settled(&progress, &worktree());

    // Assert
    assert!(settled);
    assert!(!other_revision);
    assert!(!other_graph);
}

#[test]
fn a_github_or_gitlab_remote_publishes_and_the_forge_comes_before_consent() {
    // Arrange
    let cases = [
        (Some(ForgeKind::GitLab), NodePublishConsent::Allowed),
        (Some(ForgeKind::GitHub), NodePublishConsent::Allowed),
        (None, NodePublishConsent::Allowed),
        (None, NodePublishConsent::Undecided),
        (Some(ForgeKind::GitLab), NodePublishConsent::Declined),
        (Some(ForgeKind::GitLab), NodePublishConsent::Undecided),
        (Some(ForgeKind::GitHub), NodePublishConsent::Undecided),
    ];

    // Act
    let readiness = cases.map(|(forge, consent)| {
        decide(NodePublishFacts {
            consent,
            forge,
            ..ready()
        })
    });

    // Assert
    assert_eq!(
        readiness,
        [
            NodePublishReadiness::Ready,
            NodePublishReadiness::Ready,
            NodePublishReadiness::Wait(NodePublishWait::ForgeNotSupported),
            NodePublishReadiness::Wait(NodePublishWait::ForgeNotSupported),
            NodePublishReadiness::Wait(NodePublishWait::Declined),
            NodePublishReadiness::Wait(NodePublishWait::AwaitingConsent),
            NodePublishReadiness::Wait(NodePublishWait::AwaitingConsent),
        ]
    );
}

#[test]
fn a_remote_git_refuses_to_push_to_holds_back_before_any_decision() {
    // Arrange
    let refusals = [
        (
            NodeRemoteRefusal::NotConfigured,
            NodePublishProblem::RemoteNotConfigured,
        ),
        (
            NodeRemoteRefusal::PushUrlDiffers,
            NodePublishProblem::PushUrlDiffers,
        ),
        (
            NodeRemoteRefusal::SeveralUrls,
            NodePublishProblem::SeveralUrls,
        ),
        (NodeRemoteRefusal::Mirror, NodePublishProblem::Mirror),
        (
            NodeRemoteRefusal::RemoteHelper,
            NodePublishProblem::RemoteHelper,
        ),
        (
            NodeRemoteRefusal::UnsafeAddress,
            NodePublishProblem::UnsafeAddress,
        ),
    ];

    for (refusal, problem) in refusals {
        // Act
        let held = NodePublishCheck::forge(Some(ForgeKind::GitHub))
            .map(|on_forge| on_forge.remote(Some(refusal)).map(|_| ()));

        // Assert
        assert_eq!(held, Ok(Err(problem)), "{refusal:?}");
    }
}
