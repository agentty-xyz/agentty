//! Polling node pull requests against a scripted forge and an in-memory
//! store: which records a pass reads, how many per pass, idle and backoff
//! across passes, the host's wording of what a read found, and how the
//! reducer stores a reading once.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ag_forge::{
    ForgeComponent, ForgeKind, MockReviewRequestClient, ReviewCheckFailure, ReviewCheckHold,
    ReviewCheckHoldReason, ReviewRequestAttention, ReviewRequestError, ReviewRequestHead,
    ReviewRequestState,
};
use ag_git::{GitError, MockGitClient};
use ag_session::{NodePullRequestState, TaskWorktreeId, TranscriptNotice};
use ag_store::{
    DbError, MockNodePullRequestRepository, NODE_PULL_REQUEST_STATUS_MAX_CHARS, NodePublishIntent,
    NodePullRequestFound,
};
use ag_telemetry::Outcome;
use tokio::sync::mpsc;

use super::{
    NodeChecksReading, NodePullRequestPoll, NodePullRequestPoller, NodePullRequestReading,
    NodePullRequestSources, check_facts, is_forge_unreachable, status_text, store_poll,
};
use crate::app::AppEvent;
use crate::app::service::test_support::accepting_session_commands;
use crate::app::sync::SyncContext;
use crate::infra::clock::Clock;
use crate::infra::db::AppRepositories;
use crate::infra::fs::MockFsClient;

/// The session whose records the passes poll.
const SESSION: &str = "session";

/// A session on no polled page.
const OTHER_SESSION: &str = "other";

/// The commit the host pushed to every seeded record.
const PUSHED: &str = "1111111111111111111111111111111111111111";

/// When the test clock reads: after the store's own clock dated the
/// seeded records, so a read at this time is the latest.
const NOW: i64 = 4_102_444_800;

/// A wall clock that always reads [`NOW`].
struct TestClock;

impl Clock for TestClock {
    fn now_instant(&self) -> Instant {
        Instant::now()
    }

    fn now_system_time(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(NOW.unsigned_abs())
    }
}

/// A forge answer to one read of the pull request a display id names.
type Answer<T> = Arc<dyn Fn(&str) -> Result<T, ReviewRequestError> + Send + Sync>;

/// A forge answer to one head read.
type HeadAnswer = Answer<ReviewRequestHead>;

/// A forge answer to one checks read.
type ChecksAnswer = Answer<ReviewRequestAttention>;

/// The display ids each kind of forge read asked for, in order.
#[derive(Clone, Default)]
struct Reads {
    checks: Arc<Mutex<Vec<String>>>,
    heads: Arc<Mutex<Vec<String>>>,
}

impl Reads {
    fn heads(&self) -> Vec<String> {
        self.heads.lock().expect("reads").clone()
    }

    fn checks(&self) -> Vec<String> {
        self.checks.lock().expect("reads").clone()
    }

    fn head_count(&self) -> usize {
        self.heads.lock().expect("reads").len()
    }
}

/// A forge that answers head reads with `head` and checks reads with
/// `checks`, recording each in `reads`.
fn forge(reads: &Reads, head: HeadAnswer, checks: ChecksAnswer) -> MockReviewRequestClient {
    let mut client = MockReviewRequestClient::new();
    client
        .expect_detect_remote()
        .returning(|url| ag_forge::detect_remote(&url));
    let heads = Arc::clone(&reads.heads);
    client
        .expect_review_request_head()
        .returning(move |_, display_id| {
            heads.lock().expect("reads").push(display_id.clone());
            let answer = head(&display_id);

            Box::pin(async move { answer })
        });
    let checks_reads = Arc::clone(&reads.checks);
    client
        .expect_fetch_review_request_checks()
        .returning(move |_, display_id| {
            checks_reads.lock().expect("reads").push(display_id.clone());
            let answer = checks(&display_id);

            Box::pin(async move { answer })
        });

    client
}

/// A head answer: open on the pushed commit, as a draft.
fn open_head() -> HeadAnswer {
    head_in(ReviewRequestState::Open, PUSHED, true)
}

/// A head answer in `state` at `commit`.
fn head_in(state: ReviewRequestState, commit: &'static str, is_draft: bool) -> HeadAnswer {
    Arc::new(move |display_id| {
        Ok(ReviewRequestHead {
            display_id: display_id.to_string(),
            head_commit: commit.to_string(),
            is_draft,
            state,
            target_branch: "main".to_string(),
            title: "Add api".to_string(),
            web_url: String::new(),
        })
    })
}

/// A checks answer of `checks` on the pushed commit.
fn checks_of(checks: ReviewRequestAttention) -> ChecksAnswer {
    Arc::new(move |_| {
        Ok(ReviewRequestAttention {
            head_commit: PUSHED.to_string(),
            ..checks.clone()
        })
    })
}

/// Checks that are still running.
fn running() -> ChecksAnswer {
    checks_of(ReviewRequestAttention {
        has_pending_checks: true,
        ..ReviewRequestAttention::default()
    })
}

/// Checks that passed.
fn passed() -> ChecksAnswer {
    checks_of(ReviewRequestAttention {
        succeeded_check_count: 2,
        ..ReviewRequestAttention::default()
    })
}

/// An answer the test expects no read to ask for, which each such test
/// checks through [`Reads`]; asked anyway, it fails the read.
fn unasked<T>() -> Answer<T> {
    Arc::new(|display_id| {
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: format!("{display_id} was not to be read"),
        })
    })
}

/// A store holding the two sessions.
async fn store() -> AppRepositories {
    let db = AppRepositories::in_memory().await.expect("store");
    let project = db
        .projects()
        .upsert_project("/tmp/project", None)
        .await
        .expect("project");
    for session_id in [SESSION, OTHER_SESSION] {
        db.sessions()
            .insert_session(session_id, "gpt-5.6-sol", "main", "Review", project)
            .await
            .expect("session");
    }

    db
}

/// Worktree `worktree_id` of `session_id`.
fn worktree(session_id: &str, worktree_id: &str) -> TaskWorktreeId {
    TaskWorktreeId {
        session_id: session_id.into(),
        worktree_id: worktree_id.into(),
    }
}

/// Starts generation 1 of `worktree` and moves it as far as `state`, open
/// as `display_id` at `web_url` when it gets there.
async fn seed(
    db: &AppRepositories,
    worktree: &TaskWorktreeId,
    state: NodePullRequestState,
    display_id: &str,
    web_url: &str,
) {
    let records = db.node_pull_requests();
    let intent = NodePublishIntent {
        worktree: worktree.clone(),
        generation: 1,
        graph_id: "graph".into(),
        node_id: "api".into(),
        remote_name: "origin".into(),
        head_branch: format!("wt/{}", worktree.worktree_id),
        base_branch: "main".into(),
        base_worktree: None,
        intended_commit: PUSHED.into(),
    };
    records
        .begin_node_publish(&intent, None)
        .await
        .expect("begin");
    if state == NodePullRequestState::Publishing {
        return;
    }
    records
        .record_node_pushed(worktree, 1, PUSHED)
        .await
        .expect("pushed");
    if state == NodePullRequestState::Pushed {
        return;
    }
    let found = NodePullRequestFound {
        display_id: display_id.into(),
        forge_kind: ForgeKind::GitHub,
        web_url: web_url.into(),
        title: "Add api".into(),
        is_draft: true,
    };
    records
        .record_node_pull_request_found(worktree, 1, &found, state)
        .await
        .expect("found");
}

/// Seeds worktree `worktree_id` of [`SESSION`] open as `#<number>`.
async fn seed_open(db: &AppRepositories, worktree_id: &str, number: u32) -> TaskWorktreeId {
    let worktree = worktree(SESSION, worktree_id);
    seed(
        db,
        &worktree,
        NodePullRequestState::Open,
        &format!("#{number}"),
        &format!("https://github.com/o/r/pull/{number}"),
    )
    .await;

    worktree
}

/// The latest record of `worktree`.
async fn latest(db: &AppRepositories, worktree: &TaskWorktreeId) -> ag_session::NodePullRequest {
    db.node_pull_requests()
        .load_node_pull_request(worktree)
        .await
        .expect("load")
        .expect("a record")
}

/// A context polling [`SESSION`] in `db` against `client` and `git_client`.
fn context(
    db: &AppRepositories,
    client: MockReviewRequestClient,
    git_client: MockGitClient,
) -> SyncContext {
    SyncContext {
        run_client: Arc::new(ag_worker::MockRunClient::new()),
        generation: 7,
        fs_client: Arc::new(MockFsClient::new()),
        git_client: Arc::new(git_client),
        node_pull_requests: Some(NodePullRequestSources {
            clock: Arc::new(TestClock),
            db: db.clone(),
            session_ids: vec![SESSION.into()],
        }),
        project_branch_name: Some("main".to_string()),
        project_id: 1,
        project_name: "agentty".to_string(),
        review_request_client: Arc::new(client),
        review_request_sync_targets: Vec::new(),
        session_commands: accepting_session_commands(),
        session_git_status_targets: Vec::new(),
        working_dir: PathBuf::from("/tmp/project"),
    }
}

/// What one pass sent the reducer.
#[derive(Default)]
struct Sent {
    notices: Vec<String>,
    polls: Vec<(u64, NodePullRequestPoll)>,
}

/// Runs one pass of `poller` and returns its outcome and what it sent.
async fn pass(poller: &mut NodePullRequestPoller, context: &SyncContext) -> (Outcome, Sent) {
    pass_while(poller, context, || false).await
}

/// Runs one pass of `poller`, stale once `is_stale` says so.
async fn pass_while(
    poller: &mut NodePullRequestPoller,
    context: &SyncContext,
    is_stale: impl Fn() -> bool,
) -> (Outcome, Sent) {
    let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();
    let outcome = poller.run_pass(context, is_stale, &app_event_tx).await;
    let mut sent = Sent::default();
    let mut others = Vec::new();
    while let Ok(event) = app_event_rx.try_recv() {
        match event {
            AppEvent::NodePullRequestPolled { generation, poll } => {
                sent.polls.push((generation, *poll));
            }
            AppEvent::SessionWorkflowNoticeUpdated { notice, .. } => sent.notices.push(notice),
            other => others.push(format!("{other:?}")),
        }
    }
    assert_eq!(others, Vec::<String>::new(), "a pass sends nothing else");

    (outcome, sent)
}

/// The name of `outcome`.
fn name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Completed => "completed",
        Outcome::Failed => "failed",
        Outcome::Canceled => "canceled",
    }
}

/// The readings `sent` carries.
fn readings(sent: &Sent) -> Vec<NodePullRequestReading> {
    sent.polls
        .iter()
        .map(|(_, poll)| poll.reading.clone())
        .collect()
}

/// An open draft's reading of `summary`.
fn open_reading(summary: &str, has_pending_checks: bool) -> NodePullRequestReading {
    NodePullRequestReading {
        checks: None,
        has_pending_checks,
        is_draft: true,
        state: NodePullRequestState::Open,
        status_summary: Some(summary.to_string()),
    }
}

/// [`open_reading`] carrying `attention` on the pushed commit, read with
/// both branches on the remote when `branches_present`.
fn checked_reading(
    summary: &str,
    attention: ReviewRequestAttention,
    branches_present: bool,
) -> NodePullRequestReading {
    let reading = open_reading(summary, attention.has_pending_checks);

    NodePullRequestReading {
        checks: Some(NodeChecksReading {
            attention: ReviewRequestAttention {
                head_commit: PUSHED.to_string(),
                ..attention
            },
            branches_present,
        }),
        ..reading
    }
}

#[tokio::test]
async fn a_pass_reads_the_open_records_of_its_sessions_only() {
    // Arrange
    let db = store().await;
    let open = seed_open(&db, "api", 1).await;
    seed(
        &db,
        &worktree(SESSION, "publishing"),
        NodePullRequestState::Publishing,
        "",
        "",
    )
    .await;
    seed(
        &db,
        &worktree(SESSION, "pushed"),
        NodePullRequestState::Pushed,
        "",
        "",
    )
    .await;
    seed(
        &db,
        &worktree(SESSION, "merged"),
        NodePullRequestState::Merged,
        "#2",
        "https://github.com/o/r/pull/2",
    )
    .await;
    seed(
        &db,
        &worktree(OTHER_SESSION, "elsewhere"),
        NodePullRequestState::Open,
        "#3",
        "https://github.com/o/r/pull/3",
    )
    .await;
    let reads = Reads::default();
    let context = context(
        &db,
        forge(&reads, open_head(), running()),
        MockGitClient::new(),
    );
    let mut poller = NodePullRequestPoller::default();

    // Act
    let (outcome, sent) = pass(&mut poller, &context).await;

    // Assert
    assert_eq!(name(outcome), "completed");
    assert_eq!(reads.heads(), ["#1"]);
    assert_eq!(reads.checks(), ["#1"]);
    assert_eq!(
        sent.polls,
        [(
            7,
            NodePullRequestPoll {
                display_id: "#1".into(),
                forge_kind: ForgeKind::GitHub,
                generation: 1,
                is_draft: true,
                node_id: "api".into(),
                pushed_commit: Some(PUSHED.into()),
                reading: checked_reading(
                    "checks running",
                    ReviewRequestAttention {
                        has_pending_checks: true,
                        ..ReviewRequestAttention::default()
                    },
                    true,
                ),
                refreshed_at: NOW,
                worktree: open,
            }
        )]
    );
}

#[tokio::test]
async fn a_context_without_sources_polls_nothing() {
    // Arrange
    let db = store().await;
    let context = SyncContext {
        node_pull_requests: None,
        ..context(&db, MockReviewRequestClient::new(), MockGitClient::new())
    };
    let mut poller = NodePullRequestPoller::default();

    // Act
    let (outcome, sent) = pass(&mut poller, &context).await;

    // Assert
    assert_eq!(name(outcome), "completed");
    assert_eq!(sent.polls, []);
}

#[tokio::test]
async fn five_open_pull_requests_are_read_four_then_one_per_pass() {
    // Arrange
    let db = store().await;
    for number in 1..=5 {
        seed_open(&db, &format!("node{number}"), number).await;
    }
    let reads = Reads::default();
    let context = context(
        &db,
        forge(&reads, open_head(), running()),
        MockGitClient::new(),
    );
    let mut poller = NodePullRequestPoller::default();

    // Act
    let mut per_pass = Vec::new();
    for _ in 0..4 {
        let before = reads.head_count();
        pass(&mut poller, &context).await;
        per_pass.push(reads.head_count() - before);
    }

    // Assert
    assert_eq!(per_pass, [4, 1, 4, 1]);
    assert_eq!(
        reads.heads()[..5],
        ["#1", "#2", "#3", "#4", "#5"],
        "a round reads every target once, in a fixed order"
    );
}

#[tokio::test]
async fn an_unchanged_reading_goes_idle_while_running_checks_keep_the_full_cadence() {
    // Arrange
    let db = store().await;
    seed_open(&db, "api", 1).await;
    let quiet_reads = Reads::default();
    let quiet = context(
        &db,
        forge(&quiet_reads, open_head(), passed()),
        MockGitClient::new(),
    );
    let running_reads = Reads::default();
    let busy = context(
        &db,
        forge(&running_reads, open_head(), running()),
        MockGitClient::new(),
    );
    let mut quiet_poller = NodePullRequestPoller::default();
    let mut busy_poller = NodePullRequestPoller::default();

    // Act
    let mut quiet_passes = Vec::new();
    for pass_index in 0..9 {
        let before = quiet_reads.head_count();
        pass(&mut quiet_poller, &quiet).await;
        pass(&mut busy_poller, &busy).await;
        if quiet_reads.head_count() > before {
            quiet_passes.push(pass_index);
        }
    }

    // Assert
    assert_eq!(
        quiet_passes,
        [0, 1, 2, 3, 8],
        "idle after three unchanged readings, then every fifth pass"
    );
    assert_eq!(running_reads.head_count(), 9);
}

#[tokio::test]
async fn a_failing_read_backs_off_and_is_said_once_after_three_failures() {
    // Arrange
    crate::test_support::enable_tracing_log_fallback();
    let db = store().await;
    seed_open(&db, "api", 1).await;
    let reads = Reads::default();
    let failing: HeadAnswer = Arc::new(|_| {
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: "rate limited".into(),
        })
    });
    let context = context(&db, forge(&reads, failing, unasked()), MockGitClient::new());
    let mut poller = NodePullRequestPoller::default();

    // Act
    let mut read_passes = Vec::new();
    let mut notices = Vec::new();
    let mut outcomes = Vec::new();
    for pass_index in 0..8 {
        let before = reads.head_count();
        let (outcome, sent) = pass(&mut poller, &context).await;
        outcomes.push(name(outcome));
        notices.extend(sent.notices);
        if reads.head_count() > before {
            read_passes.push(pass_index);
        }
    }

    // Assert
    assert_eq!(read_passes, [0, 1, 3, 7]);
    assert_eq!(outcomes[0], "failed");
    assert_eq!(outcomes[2], "completed", "a pass in backoff reads nothing");
    assert_eq!(notices.len(), 1);
    assert!(notices[0].starts_with(
        "[Pull Request] Could not read pull request #1 of node \"api\" 3 times in a row; Agentty \
         keeps trying less often. Last error: "
    ));
    assert!(notices[0].contains("rate limited"));
}

#[tokio::test]
async fn a_signed_out_forge_ends_the_pass() {
    // Arrange
    let db = store().await;
    seed_open(&db, "api", 1).await;
    seed_open(&db, "web", 2).await;
    let reads = Reads::default();
    let signed_out: HeadAnswer = Arc::new(|_| {
        Err(ReviewRequestError::AuthenticationRequired {
            forge_kind: ForgeKind::GitHub,
            host: "github.com".into(),
            detail: None,
        })
    });
    let context = context(
        &db,
        forge(&reads, signed_out, unasked()),
        MockGitClient::new(),
    );
    let mut poller = NodePullRequestPoller::default();

    // Act
    let (outcome, sent) = pass(&mut poller, &context).await;

    // Assert
    assert_eq!(name(outcome), "failed");
    assert_eq!(reads.heads(), ["#1"]);
    assert_eq!(sent.polls, []);
}

#[tokio::test]
async fn two_failed_reads_end_a_pass() {
    // Arrange
    let db = store().await;
    for number in 1..=3 {
        seed_open(&db, &format!("node{number}"), number).await;
    }
    let reads = Reads::default();
    let failing: HeadAnswer = Arc::new(|_| {
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: "server error".into(),
        })
    });
    let context = context(&db, forge(&reads, failing, unasked()), MockGitClient::new());
    let mut poller = NodePullRequestPoller::default();

    // Act
    let (outcome, sent) = pass(&mut poller, &context).await;

    // Assert
    assert_eq!(name(outcome), "failed");
    assert_eq!(reads.heads(), ["#1", "#2"]);
    assert_eq!(sent.polls, []);
}

#[tokio::test]
async fn a_pass_over_stale_targets_stops_sends_nothing_and_skips_no_target() {
    // Arrange
    let db = store().await;
    seed_open(&db, "api", 1).await;
    seed_open(&db, "web", 2).await;
    let reads = Reads::default();
    let context = context(
        &db,
        forge(&reads, open_head(), running()),
        MockGitClient::new(),
    );
    let mut poller = NodePullRequestPoller::default();
    let checks = AtomicUsize::new(0);

    // Act
    let (before_read, before_sent) = pass_while(&mut poller, &context, || true).await;
    let (after_read, after_sent) = pass_while(&mut poller, &context, || {
        checks.fetch_add(1, Ordering::SeqCst) > 0
    })
    .await;
    let (_, next_sent) = pass(&mut poller, &context).await;

    // Assert
    assert_eq!(name(before_read), "canceled");
    assert_eq!(name(after_read), "canceled");
    assert_eq!(before_sent.polls, []);
    assert_eq!(after_sent.polls, []);
    assert_eq!(
        reads.heads(),
        ["#1", "#2"],
        "the first target stays due after a pass canceled before reading it"
    );
    assert_eq!(next_sent.polls.len(), 1);
}

#[tokio::test]
async fn a_merged_or_closed_pull_request_is_read_without_its_checks() {
    for (state, expected) in [
        (ReviewRequestState::Merged, NodePullRequestState::Merged),
        (ReviewRequestState::Closed, NodePullRequestState::Closed),
    ] {
        // Arrange
        let db = store().await;
        seed_open(&db, "api", 1).await;
        let reads = Reads::default();
        let context = context(
            &db,
            forge(&reads, head_in(state, PUSHED, false), unasked()),
            MockGitClient::new(),
        );
        let mut poller = NodePullRequestPoller::default();

        // Act
        let (_, sent) = pass(&mut poller, &context).await;

        // Assert
        assert_eq!(
            readings(&sent),
            [NodePullRequestReading {
                checks: None,
                has_pending_checks: false,
                is_draft: false,
                state: expected,
                status_summary: None,
            }]
        );
        assert_eq!(reads.checks(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn a_head_agentty_did_not_push_is_said_without_reading_checks() {
    // Arrange
    let db = store().await;
    seed_open(&db, "api", 1).await;
    let reads = Reads::default();
    let context = context(
        &db,
        forge(
            &reads,
            head_in(
                ReviewRequestState::Open,
                "2222222222222222222222222222222222222222",
                true,
            ),
            unasked(),
        ),
        MockGitClient::new(),
    );
    let mut poller = NodePullRequestPoller::default();

    // Act
    let (_, sent) = pass(&mut poller, &context).await;

    // Assert
    assert_eq!(
        readings(&sent),
        [open_reading("shows a commit Agentty did not push", false)]
    );
}

#[tokio::test]
async fn checks_of_a_commit_pushed_between_the_reads_are_not_said() {
    // Arrange
    let db = store().await;
    seed_open(&db, "api", 1).await;
    let reads = Reads::default();
    let later_checks: ChecksAnswer = Arc::new(|_| {
        Ok(ReviewRequestAttention {
            head_commit: "2222222222222222222222222222222222222222".to_string(),
            succeeded_check_count: 1,
            ..ReviewRequestAttention::default()
        })
    });
    let context = context(
        &db,
        forge(&reads, open_head(), later_checks),
        MockGitClient::new(),
    );
    let mut poller = NodePullRequestPoller::default();

    // Act
    let (_, sent) = pass(&mut poller, &context).await;

    // Assert
    assert_eq!(reads.checks(), ["#1"]);
    assert_eq!(
        readings(&sent),
        [open_reading("shows a commit Agentty did not push", false)]
    );
}

#[tokio::test]
async fn an_address_that_names_no_pull_request_fails_without_a_forge_read() {
    // Arrange
    let db = store().await;
    seed(
        &db,
        &worktree(SESSION, "api"),
        NodePullRequestState::Open,
        "#1",
        "https://github.com/o/r/issues/1",
    )
    .await;
    let reads = Reads::default();
    let context = context(
        &db,
        forge(&reads, unasked(), unasked()),
        MockGitClient::new(),
    );
    let mut poller = NodePullRequestPoller::default();

    // Act
    let (outcome, sent) = pass(&mut poller, &context).await;

    // Assert
    assert_eq!(name(outcome), "failed");
    assert_eq!(reads.heads(), Vec::<String>::new());
    assert_eq!(sent.polls, []);
}

#[tokio::test]
async fn a_store_that_cannot_list_records_fails_the_pass_without_forge_reads() {
    // Arrange
    let db = store().await;
    let mut records = MockNodePullRequestRepository::new();
    records.expect_list_node_pull_requests().returning(|_| {
        Err(DbError::InvalidData {
            entity: "node pull request",
            reason: "unreadable".into(),
        })
    });
    let db = db.with_node_pull_request_repository(Arc::new(records));
    let reads = Reads::default();
    let context = context(
        &db,
        forge(&reads, unasked(), unasked()),
        MockGitClient::new(),
    );
    let mut poller = NodePullRequestPoller::default();

    // Act
    let (outcome, sent) = pass(&mut poller, &context).await;

    // Assert
    assert_eq!(name(outcome), "failed");
    assert_eq!(reads.heads(), Vec::<String>::new());
    assert_eq!(sent.polls, []);
}

/// A Git client whose remote holds the branches `present` names.
fn remote_holding(present: &'static [&'static str]) -> MockGitClient {
    let mut git_client = remote_reachable();
    git_client
        .expect_remote_branch_head()
        .returning(move |_, _, branch| {
            let head = present
                .contains(&branch.as_str())
                .then(|| PUSHED.to_string());

            Box::pin(async move { Ok(head) })
        });

    git_client
}

/// A Git client that names the checkout's Git directory and remote, for a
/// test to add the branch reads.
fn remote_reachable() -> MockGitClient {
    let mut git_client = MockGitClient::new();
    git_client
        .expect_repository_common_dir()
        .returning(|_| Box::pin(async { Ok(PathBuf::from("/tmp/project/.git")) }));

    git_client
}

/// A Git command that failed.
fn git_failure() -> GitError {
    GitError::CommandFailed {
        command: "git".into(),
        stderr: "failed".into(),
    }
}

#[tokio::test]
async fn a_conflict_is_said_as_a_missing_branch_when_the_remote_lacks_one() {
    let conflict = ReviewRequestAttention {
        has_merge_conflict: true,
        succeeded_check_count: 1,
        ..ReviewRequestAttention::default()
    };
    let conflicting = || checks_of(conflict.clone());
    let mut no_repository = MockGitClient::new();
    no_repository
        .expect_repository_common_dir()
        .returning(|_| Box::pin(async { Err(git_failure()) }));
    // A session with no recorded remote reads no branch at all.
    let no_record = remote_reachable();
    let mut unreachable = remote_reachable();
    unreachable
        .expect_remote_branch_head()
        .returning(|_, _, _| Box::pin(async { Err(git_failure()) }));
    for (git_client, expected, branches_present, has_record) in [
        (
            remote_holding(&["main", "wt/api"]),
            "conflicts with main",
            true,
            true,
        ),
        (
            remote_holding(&["wt/api"]),
            "main is not on the remote",
            false,
            true,
        ),
        (
            remote_holding(&["main"]),
            "its branch is not on the remote",
            false,
            true,
        ),
        (no_repository, "conflicts with main", true, true),
        (no_record, "conflicts with main", true, false),
        (unreachable, "conflicts with main", true, true),
    ] {
        // Arrange
        let db = store().await;
        if has_record {
            crate::test_support::record_test_origin(&db, SESSION).await;
        }
        seed_open(&db, "api", 1).await;
        let reads = Reads::default();
        let context = context(&db, forge(&reads, open_head(), conflicting()), git_client);
        let mut poller = NodePullRequestPoller::default();

        // Act
        let (_, sent) = pass(&mut poller, &context).await;

        // Assert
        assert_eq!(
            readings(&sent),
            [checked_reading(
                &format!("{expected}, checks passed"),
                conflict.clone(),
                branches_present
            )]
        );
    }
}

#[test]
fn check_facts_are_worded_by_the_host() {
    // Arrange
    let failure = |name: &str| ReviewCheckFailure {
        name: name.into(),
        outcome: "Failure".into(),
        rerun_id: None,
        web_url: None,
    };
    let hold = ReviewCheckHold {
        name: "deploy".into(),
        reason: ReviewCheckHoldReason::WaitsForPerson,
        web_url: None,
    };
    let cases = [
        (ReviewRequestAttention::default(), "no checks reported"),
        (
            ReviewRequestAttention {
                has_only_skipped_checks: true,
                ..ReviewRequestAttention::default()
            },
            "checks skipped",
        ),
        (
            ReviewRequestAttention {
                succeeded_check_count: 3,
                ..ReviewRequestAttention::default()
            },
            "checks passed",
        ),
        (
            ReviewRequestAttention {
                has_pending_checks: true,
                succeeded_check_count: 3,
                ..ReviewRequestAttention::default()
            },
            "checks running",
        ),
        (
            ReviewRequestAttention {
                failed_checks: vec![failure("test")],
                ..ReviewRequestAttention::default()
            },
            "1 check failed",
        ),
        (
            ReviewRequestAttention {
                failed_checks: vec![failure("test"), failure("lint")],
                has_merge_conflict: true,
                has_pending_checks: true,
                held_checks: vec![hold.clone(), hold],
                ..ReviewRequestAttention::default()
            },
            "conflicts with main, 2 checks failed, 2 checks held, checks running",
        ),
    ];

    // Act
    let texts = cases
        .iter()
        .map(|(checks, _)| status_text(&check_facts(checks, "main", None), true))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        texts,
        cases
            .iter()
            .map(|(_, expected)| (*expected).to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_pull_request_out_of_draft_is_said_ready_for_review_first() {
    // Act
    let text = status_text(&["checks passed".to_string()], false);

    // Assert
    assert_eq!(text, "ready for review, checks passed");
}

#[test]
fn a_long_status_is_cut_to_what_the_store_keeps() {
    // Arrange
    let checks = ReviewRequestAttention {
        has_merge_conflict: true,
        ..ReviewRequestAttention::default()
    };

    // Act
    let text = status_text(&check_facts(&checks, &"b".repeat(400), None), true);

    // Assert
    assert_eq!(text.chars().count(), NODE_PULL_REQUEST_STATUS_MAX_CHARS);
    assert!(text.starts_with("conflicts with bbb"));
}

#[test]
fn only_failures_every_target_meets_end_a_pass() {
    // Arrange
    let unreachable = [
        ReviewRequestError::CliNotInstalled {
            forge_kind: ForgeKind::GitHub,
        },
        ReviewRequestError::AuthenticationRequired {
            forge_kind: ForgeKind::GitHub,
            host: "github.com".into(),
            detail: None,
        },
        ReviewRequestError::HostResolutionFailed {
            forge_kind: ForgeKind::GitHub,
            host: "github.com".into(),
        },
        ReviewRequestError::UnsupportedVersion {
            forge_kind: ForgeKind::GitLab,
            component: ForgeComponent::Server,
            found: None,
            needed: "15.6.0".into(),
        },
    ];
    let own = ReviewRequestError::OperationFailed {
        forge_kind: ForgeKind::GitHub,
        message: "not found".into(),
    };

    // Act
    let ends = unreachable
        .iter()
        .map(is_forge_unreachable)
        .collect::<Vec<_>>();
    let own_ends = is_forge_unreachable(&own);

    // Assert
    assert_eq!(ends, [true, true, true, true]);
    assert!(!own_ends);
}

/// The poll of the open `#1` of `worktree` read as `reading`.
fn poll_of(worktree: &TaskWorktreeId, reading: NodePullRequestReading) -> NodePullRequestPoll {
    NodePullRequestPoll {
        display_id: "#1".into(),
        forge_kind: ForgeKind::GitHub,
        generation: 1,
        is_draft: true,
        node_id: "api".into(),
        pushed_commit: Some(PUSHED.into()),
        reading,
        refreshed_at: NOW,
        worktree: worktree.clone(),
    }
}

/// A reading in final `state`, which a forge shows as no draft.
fn finished(state: NodePullRequestState) -> NodePullRequestReading {
    NodePullRequestReading {
        checks: None,
        has_pending_checks: false,
        is_draft: false,
        state,
        status_summary: None,
    }
}

#[tokio::test]
async fn an_open_reading_is_stored_on_the_record() {
    // Arrange
    let db = store().await;
    let api = seed_open(&db, "api", 1).await;

    // Act
    let notice = store_poll(
        &db,
        &poll_of(
            &api,
            NodePullRequestReading {
                is_draft: false,
                ..open_reading("ready for review, 2 checks failed", false)
            },
        ),
    )
    .await;

    // Assert
    let record = latest(&db, &api).await;
    assert_eq!(notice, None);
    assert_eq!(
        (
            record.status_summary.as_deref(),
            record.is_draft,
            record.last_refreshed_at
        ),
        (Some("ready for review, 2 checks failed"), false, Some(NOW))
    );
}

#[tokio::test]
async fn an_open_reading_of_another_commit_or_generation_is_dropped() {
    // Arrange
    let db = store().await;
    let api = seed_open(&db, "api", 1).await;
    let older_commit = NodePullRequestPoll {
        pushed_commit: Some("0000000000000000000000000000000000000000".into()),
        ..poll_of(&api, open_reading("checks passed", false))
    };
    let other_generation = NodePullRequestPoll {
        generation: 2,
        ..poll_of(&api, open_reading("checks passed", false))
    };
    let missing = poll_of(
        &worktree(SESSION, "gone"),
        open_reading("checks passed", false),
    );

    // Act
    for poll in [older_commit, other_generation, missing] {
        assert_eq!(store_poll(&db, &poll).await, None);
    }

    // Assert
    assert_eq!(latest(&db, &api).await.status_summary, None);
}

#[tokio::test]
async fn a_merge_or_close_is_recorded_and_said_once_as_the_record_last_showed_it() {
    for (state, was_draft, said) in [
        (
            NodePullRequestState::Merged,
            true,
            "Draft #1 for node \"api\" was merged",
        ),
        (
            NodePullRequestState::Closed,
            false,
            "Pull request #1 for node \"api\" was closed and will not be reopened",
        ),
    ] {
        // Arrange
        let db = store().await;
        let api = seed_open(&db, "api", 1).await;
        let poll = NodePullRequestPoll {
            is_draft: was_draft,
            ..poll_of(&api, finished(state))
        };

        // Act
        let first = store_poll(&db, &poll).await;
        let second = store_poll(&db, &poll).await;
        let late_open = store_poll(&db, &poll_of(&api, open_reading("checks running", true))).await;

        // Assert
        assert_eq!(first, Some(TranscriptNotice::PullRequest.format(said)));
        assert_eq!(second, None, "a merge is said once");
        assert_eq!(late_open, None);
        let record = latest(&db, &api).await;
        assert_eq!(record.state, state);
        assert_eq!(
            record.status_summary, None,
            "a late open reading is dropped"
        );
    }
}

#[tokio::test]
async fn a_merge_the_publisher_recorded_first_is_not_said_again() {
    // Arrange
    let db = store().await;
    let api = seed_open(&db, "api", 1).await;
    db.node_pull_requests()
        .record_node_pull_request_finished(&api, 1, NodePullRequestState::Merged)
        .await
        .expect("finished");

    // Act
    let notice = store_poll(&db, &poll_of(&api, finished(NodePullRequestState::Merged))).await;

    // Assert
    assert_eq!(notice, None);
}

#[tokio::test]
async fn a_store_failure_stores_and_says_nothing() {
    // Arrange
    let db = store().await;
    let api = seed_open(&db, "api", 1).await;
    let failure = || DbError::InvalidData {
        entity: "node pull request",
        reason: "unwritable".into(),
    };
    let mut cannot_finish = MockNodePullRequestRepository::new();
    cannot_finish
        .expect_record_node_pull_request_finished()
        .returning(move |_, _, _| Err(failure()));
    let mut cannot_store = MockNodePullRequestRepository::new();
    cannot_store
        .expect_record_node_pull_request_status()
        .times(1)
        .returning(move |_, _, _| Err(failure()));

    // Act
    let merged = store_poll(
        &db.with_node_pull_request_repository(Arc::new(cannot_finish)),
        &poll_of(&api, finished(NodePullRequestState::Merged)),
    )
    .await;
    let unstored = store_poll(
        &db.with_node_pull_request_repository(Arc::new(cannot_store)),
        &poll_of(&api, open_reading("checks passed", false)),
    )
    .await;

    // Assert
    assert_eq!((merged, unstored), (None, None));
}
