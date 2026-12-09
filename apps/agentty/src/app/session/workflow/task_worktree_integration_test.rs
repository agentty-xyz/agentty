//! Freeing node worktrees whose pull request merged, against real throwaway
//! Git repositories and a scripted forge: what proves a merge, what keeps a
//! worktree and says why, and that nothing a merge did not take is removed.
//! Assertions on names derived from session identifiers compare without
//! printing them.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ag_forge::{
    MockReviewRequestClient, ReviewRequestError, ReviewRequestHead, ReviewRequestState,
};
use ag_session::{
    EnvId, ExecutionGraph, ForgeKind, GraphCompletionGate, GraphDependency, NodePullRequest,
    NodePullRequestState, TaskWorktreeId, TranscriptNotice,
};
use ag_store::{NodePublishIntent, NodePullRequestFound};

use super::super::node_publish::tests::{MOVE_RECORDS, REPOSITORY, github_forge, move_tables};
use super::super::task_worktree::tests::{Fixture, SESSION, git_in, worktree};
use super::super::task_worktree_removal::TaskWorktreeRemoval;
use super::super::task_worktree_removal::tests::{
    assert_gone, claim, claim_in, commit, operation_id, standalone_graph, writer,
};
use crate::app::SessionManager;
use crate::infra::db::TaskWorktreeState;

/// How many reads of `#7` the forge answered.
#[derive(Clone, Default)]
struct Reads(Arc<AtomicUsize>);

impl Reads {
    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

/// What the forge answers about `#7`.
#[derive(Clone)]
enum Answer {
    /// The pull request in `state`, whose head is the commit.
    Head(ReviewRequestState, String),
    /// The read fails.
    Fails,
}

#[tokio::test]
async fn a_merged_pull_request_frees_its_worktree_and_branch_and_says_so() {
    // Arrange
    let reads = Reads::default();
    let (mut fixture, api, head) = merged_api(true).await;
    forge(&mut fixture, &reads, [merged_at(&head)]);

    // Act
    let freed = reconcile(&fixture, false).await;

    // Assert
    assert_eq!(freed, 1);
    assert_gone(&fixture, &api).await;
    assert_eq!(
        fixture.written_notices(),
        [TranscriptNotice::Worktree
            .format("Removed the worktree of node \"api\": draft #7 was merged")]
    );
    let record = latest(&fixture, &api).await;
    assert_eq!(
        (record.state, record.problem),
        (NodePullRequestState::Merged, None),
        "the record outlives the worktree"
    );
    assert_eq!(reads.count(), 1);
    assert_eq!(
        reconcile(&fixture, false).await,
        0,
        "nothing is left to free"
    );
}

#[tokio::test]
async fn a_merge_the_forge_does_not_show_at_the_pushed_commit_keeps_the_worktree_and_says_why() {
    // Arrange: each answer is one way the proof can fail.
    let other = "b".repeat(40);
    let cases = [
        (
            Answer::Head(ReviewRequestState::Merged, other),
            "draft #7 merged from a commit Agentty did not push",
        ),
        (
            Answer::Head(ReviewRequestState::Open, "head".into()),
            "the forge no longer shows draft #7 as merged",
        ),
        (
            Answer::Head(ReviewRequestState::Closed, "head".into()),
            "the forge no longer shows draft #7 as merged",
        ),
        (Answer::Fails, "draft #7 could not be read from the forge"),
    ];

    for (answer, why) in cases {
        let (mut fixture, api, _) = merged_api(true).await;
        forge(&mut fixture, &Reads::default(), [answer]);

        // Act
        let freed = reconcile(&fixture, false).await;

        // Assert
        assert_eq!(freed, 0, "{why}");
        assert_kept(&fixture, &api, why).await;
    }
}

#[tokio::test]
async fn a_worktree_kept_for_a_failed_read_is_freed_once_the_forge_answers() {
    // Arrange: the forge fails twice, then shows the merge.
    let reads = Reads::default();
    let (mut fixture, api, head) = merged_api(true).await;
    forge(
        &mut fixture,
        &reads,
        [Answer::Fails, Answer::Fails, merged_at(&head)],
    );

    // Act
    let first = reconcile(&fixture, false).await;
    let first_problem = latest(&fixture, &api).await.problem;
    let second = reconcile(&fixture, false).await;
    let third = reconcile(&fixture, false).await;

    // Assert
    assert_eq!((first, second, third), (0, 0, 1));
    assert_eq!(
        first_problem.as_deref(),
        Some("draft #7 could not be read from the forge")
    );
    assert_gone(&fixture, &api).await;
    assert_eq!(
        latest(&fixture, &api).await.problem,
        None,
        "the reason clears"
    );
    assert_eq!(reads.count(), 3);
}

#[tokio::test]
async fn work_the_merge_did_not_take_keeps_the_worktree() {
    for case in ["moved", "dirty", "detached"] {
        // Arrange: the pull request merged at the pushed commit, then the
        // branch gained a commit, the folder gained a file, or the checkout
        // left its branch.
        let (mut fixture, api, head) = merged_api(true).await;
        forge(&mut fixture, &Reads::default(), [merged_at(&head)]);
        let folder = fixture.folder(&api);
        let why = match case {
            "moved" => {
                commit(&folder, "late.txt");

                "is not at the commit that merged"
            }
            "dirty" => {
                std::fs::write(folder.join("draft.txt"), "draft").expect("draft");

                "its folder holds changes not committed on"
            }
            _ => {
                git_in(&folder, &["checkout", "--quiet", "--detach", "main"]);

                "its checkout is not on its branch"
            }
        };

        // Act
        let freed = reconcile(&fixture, false).await;

        // Assert
        assert_eq!(freed, 0, "{case}");
        let problem = latest(&fixture, &api).await.problem.expect("a reason");
        assert!(problem.contains(why), "{case}");
        assert!(folder.exists(), "{case}: the folder stays");
        assert!(
            !fixture.git(&["branch", "--list", &api.branch()]).is_empty(),
            "{case}: the branch stays"
        );
        assert_eq!(fixture.row(&api).await.state, TaskWorktreeState::Ready);
        if case == "dirty" {
            assert!(folder.join("draft.txt").exists(), "the change stays");
        }
    }
}

#[tokio::test]
async fn a_closed_pull_request_frees_nothing() {
    // Arrange: `api` stopped, and its pull request was closed, not merged;
    // it holds a commit.
    let reads = Reads::default();
    let (mut fixture, api, head) = merged_api(true).await;
    forge(&mut fixture, &reads, [merged_at(&head)]);
    close(&fixture, &api).await;

    // Act
    let freed = reconcile(&fixture, false).await;

    // Assert
    assert_eq!(freed, 0);
    assert_eq!(reads.count(), 0, "nothing was proven");
    assert!(fixture.folder(&api).exists());
    assert_eq!(latest(&fixture, &api).await.problem, None);
}

#[tokio::test]
async fn a_node_that_has_not_stopped_keeps_its_worktree_without_a_forge_read() {
    // Arrange: the pull request merged while `api` runs again.
    let reads = Reads::default();
    let (mut fixture, api, head) = merged_api(false).await;
    forge(&mut fixture, &reads, [merged_at(&head)]);

    // Act
    let freed = reconcile(&fixture, false).await;

    // Assert
    assert_eq!(freed, 0);
    assert_eq!(reads.count(), 0);
    assert_kept(&fixture, &api, "its node has not stopped").await;
}

#[tokio::test]
async fn an_ended_session_frees_a_merged_worktree_without_asking_its_node() {
    // Arrange
    let (mut fixture, api, head) = merged_api(true).await;
    forge(&mut fixture, &Reads::default(), [merged_at(&head)]);

    // Act
    let freed = reconcile(&fixture, true).await;

    // Assert
    assert_eq!(freed, 1);
    assert_gone(&fixture, &api).await;
}

#[tokio::test]
async fn nodes_still_to_run_in_the_worktree_or_stacked_on_it_keep_it() {
    // Arrange: `ui` starts from `api`'s branch and has not run.
    let mut graph = standalone_graph(&["api"]);
    let mut ui = writer("ui");
    ui.env_id = EnvId::TaskWorktree(worktree("ui"));
    ui.dependencies = vec![GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: "api".into(),
    }];
    graph.nodes.push(ui);
    let (mut fixture, api, head) = merged_in(&graph, true).await;
    forge(&mut fixture, &Reads::default(), [merged_at(&head)]);

    // Act
    let freed = reconcile(&fixture, false).await;

    // Assert
    assert_eq!(freed, 0);
    assert_kept(&fixture, &api, "nodes still to run need it (ui)").await;
}

#[tokio::test]
async fn a_running_child_keeps_a_merged_worktree_until_it_settles() {
    // Arrange: a child of `api` works in its worktree.
    let mut graph = standalone_graph(&["api"]);
    let mut tests = writer("tests");
    tests.env_id = EnvId::TaskWorktree(worktree("api"));
    tests.parent_id = Some("api".into());
    graph.nodes.push(tests);
    let (mut fixture, api, head) = merged_in(&graph, true).await;
    forge(&mut fixture, &Reads::default(), [merged_at(&head)]);
    let child = claim_in(&fixture, &graph, "tests").await;

    // Act
    let busy = reconcile(&fixture, false).await;
    let busy_problem = latest(&fixture, &api).await.problem;
    fixture
        .services
        .db()
        .graph_dispatch()
        .fail(&child.record, "failed")
        .await
        .expect("failed");
    let settled = reconcile(&fixture, false).await;

    // Assert
    assert_eq!((busy, settled), (0, 1));
    assert_eq!(
        busy_problem.as_deref(),
        Some("a node is still working in it")
    );
    assert_gone(&fixture, &api).await;
    assert_eq!(latest(&fixture, &api).await.problem, None);
}

#[tokio::test]
async fn a_merged_node_whose_worktree_holds_nothing_goes_without_a_merge_proof() {
    // Arrange: nothing was committed, and the forge cannot be read.
    let (mut fixture, api, _) = merged_api(true).await;
    git_in(
        &fixture.folder(&api),
        &["reset", "--quiet", "--hard", "main"],
    );
    forge(&mut fixture, &Reads::default(), [Answer::Fails]);

    // Act
    let freed = reconcile(&fixture, false).await;

    // Assert
    assert_eq!(freed, 1);
    assert_gone(&fixture, &api).await;
    assert_eq!(
        latest(&fixture, &api).await.problem,
        None,
        "the reason it was not proven does not outlive the worktree"
    );
    assert!(
        fixture.written_notices().is_empty(),
        "no merge freed it, so no merge is named"
    );
}

#[tokio::test]
async fn a_record_that_cannot_be_read_or_names_no_pull_request_frees_nothing() {
    // Arrange: one session's records cannot be read; another's merged record
    // lost its address, and a third's no longer names a review request.
    let (mut unreadable, api, _) = merged_api(true).await;
    forge(&mut unreadable, &Reads::default(), [Answer::Fails]);
    move_tables(&unreadable, &[MOVE_RECORDS]).await;
    let (mut nameless, nameless_api, _) = merged_api(true).await;
    forge(&mut nameless, &Reads::default(), [Answer::Fails]);
    sqlx::query("UPDATE node_pull_request SET web_url = NULL")
        .execute(&nameless.pool)
        .await
        .expect("no address");
    let (mut misplaced, misplaced_api, _) = merged_api(true).await;
    forge(&mut misplaced, &Reads::default(), [Answer::Fails]);
    sqlx::query("UPDATE node_pull_request SET web_url = 'https://github.com/owner/repo'")
        .execute(&misplaced.pool)
        .await
        .expect("misplaced address");

    // Act
    let freed = [
        reconcile(&unreadable, false).await,
        reconcile(&nameless, false).await,
        reconcile(&misplaced, false).await,
    ];

    // Assert
    assert_eq!(freed, [0, 0, 0]);
    assert!(unreadable.folder(&api).exists());
    assert_kept(
        &nameless,
        &nameless_api,
        "its record does not name the pull request",
    )
    .await;
    assert_kept(
        &misplaced,
        &misplaced_api,
        "draft #7 could not be read from the forge",
    )
    .await;
}

#[tokio::test]
async fn only_a_worktree_recorded_without_an_owner_goes_without_its_owners_word() {
    // Arrange: one record lost its owner; another names an owner no graph of
    // the session shows.
    let (mut ownerless, ownerless_api, head) = merged_api(true).await;
    forge(&mut ownerless, &Reads::default(), [merged_at(&head)]);
    sqlx::query("UPDATE task_worktree SET graph_id = NULL, node_id = NULL")
        .execute(&ownerless.pool)
        .await
        .expect("ownerless");
    let (mut missing, missing_api, head) = merged_api(true).await;
    forge(&mut missing, &Reads::default(), [merged_at(&head)]);
    sqlx::query("UPDATE task_worktree SET graph_id = 'gone'")
        .execute(&missing.pool)
        .await
        .expect("owner elsewhere");

    // Act
    let freed = [
        reconcile(&ownerless, false).await,
        reconcile(&missing, false).await,
    ];

    // Assert
    assert_eq!(freed, [1, 1]);
    assert_gone(&ownerless, &ownerless_api).await;
    // The merge did not vouch for it, so the ordinary reason for a record
    // nothing can use releases its place and leaves its work on disk.
    assert_eq!(latest(&missing, &missing_api).await.problem, None);
    assert!(missing.folder(&missing_api).exists());
    assert_ne!(
        missing.git(&["branch", "--list", &missing_api.branch()]),
        "",
        "the branch stays"
    );
    assert!(
        missing
            .services
            .db()
            .task_worktrees()
            .load_task_worktree(&missing_api)
            .await
            .expect("record read")
            .is_none(),
        "only its place was released"
    );
}

#[tokio::test]
async fn a_reason_that_cannot_be_stored_still_keeps_the_worktree() {
    // Arrange: the forge cannot be read, and the record refuses the reason.
    let (mut fixture, api, _) = merged_api(true).await;
    forge(&mut fixture, &Reads::default(), [Answer::Fails]);
    sqlx::query(
        "CREATE TRIGGER refuse_problem BEFORE UPDATE ON node_pull_request BEGIN SELECT \
         RAISE(ABORT, 'refused'); END",
    )
    .execute(&fixture.pool)
    .await
    .expect("trigger");

    // Act
    let freed = reconcile(&fixture, false).await;

    // Assert
    assert_eq!(freed, 0);
    assert_eq!(latest(&fixture, &api).await.problem, None);
    assert!(fixture.folder(&api).exists());
}

#[tokio::test]
async fn a_reason_for_a_record_that_is_no_longer_the_latest_is_not_kept() {
    // Arrange: the forge cannot be read, and the store skips the update as
    // it does for a record a newer generation replaced.
    let (mut fixture, api, _) = merged_api(true).await;
    forge(&mut fixture, &Reads::default(), [Answer::Fails]);
    sqlx::query(
        "CREATE TRIGGER skip_problem BEFORE UPDATE ON node_pull_request BEGIN SELECT \
         RAISE(IGNORE); END",
    )
    .execute(&fixture.pool)
    .await
    .expect("trigger");

    // Act
    let freed = reconcile(&fixture, false).await;

    // Assert
    assert_eq!(freed, 0);
    assert_eq!(latest(&fixture, &api).await.problem, None);
    assert!(fixture.folder(&api).exists());
}

#[tokio::test]
async fn a_removal_that_fails_leaves_the_merged_record_as_it_was() {
    // Arrange: the forge shows the merge, and the store refuses to forget
    // the worktree once it is removed.
    let (mut fixture, api, head) = merged_api(true).await;
    forge(&mut fixture, &Reads::default(), [merged_at(&head)]);
    sqlx::query(
        "CREATE TRIGGER refuse_forgetting BEFORE DELETE ON task_worktree BEGIN SELECT \
         RAISE(ABORT, 'refused'); END",
    )
    .execute(&fixture.pool)
    .await
    .expect("trigger");

    // Act
    let freed = reconcile(&fixture, false).await;

    // Assert
    assert_eq!(freed, 0);
    assert_eq!(latest(&fixture, &api).await.problem, None);
    assert_eq!(fixture.written_notices(), Vec::<String>::new());
}

#[test]
fn a_removal_that_leaves_the_worktree_says_why_in_the_words_the_graph_shows() {
    // Arrange
    let outcomes = [
        TaskWorktreeRemoval::Kept("its folder holds changes".into()),
        TaskWorktreeRemoval::Busy,
        TaskWorktreeRemoval::Changed,
        TaskWorktreeRemoval::Needed(vec!["ui".into(), "docs".into()]),
        TaskWorktreeRemoval::Removed,
        TaskWorktreeRemoval::Released("work".into()),
        TaskWorktreeRemoval::Restored {
            ready: true,
            work: "work".into(),
        },
        TaskWorktreeRemoval::Missing,
    ];

    // Act
    let reasons = outcomes.map(|outcome| outcome.why_kept());

    // Assert
    assert_eq!(
        reasons,
        [
            Some("its folder holds changes".to_string()),
            Some("a node is still working in it".to_string()),
            Some("its node or record changed while it was checked".to_string()),
            Some("nodes still to run need it (ui, docs)".to_string()),
            None,
            None,
            None,
            None,
        ]
    );
}

/// [`merged_in`] the graph of node `api` alone.
async fn merged_api(stopped: bool) -> (Fixture, TaskWorktreeId, String) {
    merged_in(&standalone_graph(&["api"]), stopped).await
}

/// A session of `graph` whose node `api` committed in its worktree, merged
/// its pull request `#7` at that commit, and, with `stopped`, finished its
/// work.
async fn merged_in(graph: &ExecutionGraph, stopped: bool) -> (Fixture, TaskWorktreeId, String) {
    let fixture = Fixture::new(None).await;
    fixture
        .services
        .db()
        .graphs()
        .save_graph(graph, None)
        .await
        .expect("graph");
    let dispatch = claim(&fixture, graph, "api").await;
    let api = worktree("api");
    commit(&fixture.folder(&api), "api.txt");
    if stopped {
        fixture
            .services
            .db()
            .operations()
            .mark_session_operation_done(&operation_id(&dispatch))
            .await
            .expect("done");
    }
    let head = git_in(&fixture.folder(&api), &["rev-parse", "HEAD"]);
    let records = fixture.services.db().node_pull_requests();
    records
        .begin_node_publish(
            &NodePublishIntent {
                worktree: api.clone(),
                generation: 1,
                graph_id: "graph".into(),
                node_id: "api".into(),
                remote_name: "origin".into(),
                head_branch: api.branch(),
                base_branch: "main".into(),
                base_worktree: None,
                intended_commit: head.clone(),
            },
            None,
        )
        .await
        .expect("intent");
    records
        .record_node_pushed(&api, 1, &head)
        .await
        .expect("pushed");
    records
        .record_node_pull_request_found(
            &api,
            1,
            &NodePullRequestFound {
                display_id: "#7".into(),
                forge_kind: ForgeKind::GitHub,
                web_url: format!("{REPOSITORY}/pull/7"),
                title: "Add the api".into(),
                is_draft: true,
            },
            NodePullRequestState::Open,
        )
        .await
        .expect("open");
    records
        .record_node_pull_request_finished(&api, 1, NodePullRequestState::Merged)
        .await
        .expect("merged");

    (fixture, api, head)
}

/// Records the merged generation 1 of `id` closed instead.
async fn close(fixture: &Fixture, id: &TaskWorktreeId) {
    sqlx::query("UPDATE node_pull_request SET state = 'closed'")
        .execute(&fixture.pool)
        .await
        .expect("closed");
    assert_eq!(
        latest(fixture, id).await.state,
        NodePullRequestState::Closed
    );
}

/// The answer of a forge that shows `#7` merged at `head`.
fn merged_at(head: &str) -> Answer {
    Answer::Head(ReviewRequestState::Merged, head.to_string())
}

/// Has the services' forge answer `answers`, each once and then the last
/// again, counting its reads in `reads`.
fn forge(fixture: &mut Fixture, reads: &Reads, answers: impl IntoIterator<Item = Answer>) {
    let answers = Arc::new(Mutex::new(VecDeque::from_iter(answers)));
    let counter = reads.clone();
    let mut client: MockReviewRequestClient = github_forge();
    client
        .expect_review_request_head()
        .returning(move |_, display_id| {
            counter.0.fetch_add(1, Ordering::SeqCst);
            let mut answers = answers.lock().expect("answers");
            let answer = if answers.len() > 1 {
                answers.pop_front()
            } else {
                answers.front().cloned()
            }
            .expect("a scripted answer");
            let result = match answer {
                Answer::Head(state, head_commit) => Ok(ReviewRequestHead {
                    display_id,
                    head_commit,
                    is_draft: true,
                    state,
                    target_branch: "main".into(),
                    title: "Add the api".into(),
                    web_url: format!("{REPOSITORY}/pull/7"),
                }),
                Answer::Fails => Err(ReviewRequestError::OperationFailed {
                    forge_kind: ForgeKind::GitHub,
                    message: "unavailable".into(),
                }),
            };

            Box::pin(async move { result })
        });
    fixture.services.set_review_request_client(Arc::new(client));
}

/// Reconciles the fixture's session, which ended or not, and returns how
/// many places it freed.
async fn reconcile(fixture: &Fixture, ended: bool) -> usize {
    SessionManager::reconcile_task_worktrees(&fixture.services, SESSION, ended).await
}

/// The latest pull request record of `id`.
async fn latest(fixture: &Fixture, id: &TaskWorktreeId) -> NodePullRequest {
    fixture
        .services
        .db()
        .node_pull_requests()
        .load_node_pull_request(id)
        .await
        .expect("record read")
        .expect("a record")
}

/// Asserts that the worktree of `id` stays whole, and its merged record says
/// `why`.
async fn assert_kept(fixture: &Fixture, id: &TaskWorktreeId, why: &str) {
    assert_eq!(latest(fixture, id).await.problem.as_deref(), Some(why));
    assert!(fixture.folder(id).exists(), "{why}: the folder stays");
    assert!(
        !fixture.git(&["branch", "--list", &id.branch()]).is_empty(),
        "{why}: the branch stays"
    );
    assert_eq!(
        fixture.row(id).await.state,
        TaskWorktreeState::Ready,
        "{why}"
    );
}
