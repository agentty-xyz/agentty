//! Node pull request records move only forward, each transition once and
//! only from what the caller read, and a host reopening the database after
//! any step resumes from where it stood.

use std::sync::Arc;

use ag_session::{
    CommitIdentity, ForgeKind, NodePublishProblem, NodePullRequest, NodePullRequestState,
    NodePushNext, NodeRemoteRead, NodeRemoteReadReason, SessionId, SessionNodePublish,
    TaskWorktreeId,
};
use ag_store::{
    COMMIT_IDENTITY_MAX_CHARS, Database, DbError, NODE_FOLLOW_UP_KEY_MAX_CHARS,
    NODE_FOLLOW_UP_KEYS_MAX, NODE_PUBLISH_PROBLEM_MAX_CHARS,
    NODE_PULL_REQUEST_DISPLAY_ID_MAX_CHARS, NODE_PULL_REQUEST_STATUS_MAX_CHARS,
    NODE_PULL_REQUEST_TITLE_MAX_CHARS, NODE_PULL_REQUEST_URL_MAX_CHARS, NodeFollowUpLedger,
    NodePublishIntent, NodePublishTransition, NodePullRequestFound, NodePullRequestStatus,
};

const FIRST: &str = "1111111111111111111111111111111111111111";
const SECOND: &str = "2222222222222222222222222222222222222222";
const THIRD: &str = "3333333333333333333333333333333333333333";

fn worktree(worktree_id: &str) -> TaskWorktreeId {
    TaskWorktreeId {
        session_id: "session".into(),
        worktree_id: worktree_id.into(),
    }
}

fn intent(worktree_id: &str, commit: &str) -> NodePublishIntent {
    NodePublishIntent {
        worktree: worktree(worktree_id),
        generation: 1,
        graph_id: "graph".into(),
        node_id: format!("node-{worktree_id}"),
        remote_name: "origin".into(),
        head_branch: format!("wt/session-{worktree_id}"),
        base_branch: "main".into(),
        base_worktree: None,
        intended_commit: commit.into(),
    }
}

fn found(display_id: &str) -> NodePullRequestFound {
    NodePullRequestFound {
        display_id: display_id.into(),
        forge_kind: ForgeKind::GitHub,
        web_url: format!("https://github.com/o/r/pull/{}", &display_id[1..]),
        title: "Add the parser".into(),
        is_draft: true,
    }
}

const APPLIED: NodePublishTransition = NodePublishTransition::Applied;

fn refused(state: NodePullRequestState) -> NodePublishTransition {
    NodePublishTransition::Refused(Some(state))
}

async fn session_database() -> Result<Database, DbError> {
    let database = Database::in_memory_with_timestamp_source(Arc::new(|| 123)).await?;
    seed(&database).await?;

    Ok(database)
}

async fn seed(database: &Database) -> Result<(), DbError> {
    let project = database.projects().upsert_project("project", None).await?;
    database
        .sessions()
        .insert_session("session", "gpt-5.6-sol", "main", "Review", project)
        .await?;

    Ok(())
}

async fn latest(database: &Database, worktree_id: &str) -> Result<NodePullRequest, DbError> {
    database
        .node_pull_requests()
        .load_node_pull_request(&worktree(worktree_id))
        .await?
        .ok_or_else(|| DbError::InvalidData {
            entity: "node pull request",
            reason: format!("no record for {worktree_id}"),
        })
}

#[tokio::test]
async fn a_publish_moves_through_pushed_and_open_to_merged_once_each() -> Result<(), DbError> {
    // Arrange
    let database = session_database().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");

    // Act
    let begun = records
        .begin_node_publish(&intent("api", FIRST), None)
        .await?;
    let begun_again = records
        .begin_node_publish(&intent("api", FIRST), None)
        .await?;
    let pushed = records.record_node_pushed(&api, 1, FIRST).await?;
    let opened = records
        .record_node_pull_request_found(&api, 1, &found("#12"), NodePullRequestState::Open)
        .await?;
    let opened_twice = records
        .record_node_pull_request_found(&api, 1, &found("#13"), NodePullRequestState::Open)
        .await?;
    let merged = records
        .record_node_pull_request_finished(&api, 1, NodePullRequestState::Merged)
        .await?;
    let closed_after = records
        .record_node_pull_request_finished(&api, 1, NodePullRequestState::Closed)
        .await?;
    let record = latest(&database, "api").await?;

    // Assert
    assert_eq!([begun, pushed, opened, merged], [APPLIED; 4]);
    assert_eq!(begun_again, refused(NodePullRequestState::Publishing));
    assert_eq!(opened_twice, refused(NodePullRequestState::Open));
    assert_eq!(closed_after, refused(NodePullRequestState::Merged));
    assert_eq!(
        record,
        NodePullRequest {
            worktree: api,
            generation: 1,
            graph_id: "graph".into(),
            node_id: "node-api".into(),
            state: NodePullRequestState::Merged,
            problem: None,
            remote_name: "origin".into(),
            head_branch: "wt/session-api".into(),
            base_branch: "main".into(),
            base_worktree: None,
            intended_commit: Some(FIRST.into()),
            pushed_commit: Some(FIRST.into()),
            display_id: Some("#12".into()),
            forge_kind: Some(ForgeKind::GitHub),
            web_url: Some("https://github.com/o/r/pull/12".into()),
            title: Some("Add the parser".into()),
            status_summary: None,
            is_draft: true,
            stack_number: None,
            last_refreshed_at: Some(123),
            created_at: 123,
            updated_at: 123,
        }
    );

    Ok(())
}

#[tokio::test]
async fn an_intent_replaces_only_the_intent_the_caller_read() -> Result<(), DbError> {
    // Arrange: the host intended FIRST and may have pushed it.
    let database = session_database().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    records
        .begin_node_publish(&intent("api", FIRST), None)
        .await?;

    // Act
    let stale = records
        .begin_node_publish(&intent("api", SECOND), Some(THIRD.into()))
        .await?;
    let replaced = records
        .begin_node_publish(&intent("api", SECOND), Some(FIRST.into()))
        .await?;
    let stale_push = records.record_node_pushed(&api, 1, FIRST).await?;
    let pushed = records.record_node_pushed(&api, 1, SECOND).await?;

    // Assert
    assert_eq!(stale, refused(NodePullRequestState::Publishing));
    assert_eq!(replaced, APPLIED);
    assert_eq!(
        stale_push,
        refused(NodePullRequestState::Publishing),
        "only the intended commit counts as pushed"
    );
    assert_eq!(pushed, APPLIED);
    assert_eq!(
        latest(&database, "api").await?.pushed_commit.as_deref(),
        Some(SECOND)
    );

    Ok(())
}

#[tokio::test]
async fn a_pushed_or_open_pull_request_is_pushed_again_in_its_state() -> Result<(), DbError> {
    // Arrange: a fixer or a restack makes a new commit after each step.
    let database = session_database().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    records
        .begin_node_publish(&intent("api", FIRST), None)
        .await?;
    records.record_node_pushed(&api, 1, FIRST).await?;

    // Act
    let again_pushed = records
        .begin_node_publish(&intent("api", SECOND), Some(FIRST.into()))
        .await?;
    records.record_node_pushed(&api, 1, SECOND).await?;
    let still_pushed = latest(&database, "api").await?;
    records
        .record_node_pull_request_found(&api, 1, &found("#4"), NodePullRequestState::Open)
        .await?;
    let again_open = records
        .begin_node_publish(&intent("api", THIRD), Some(SECOND.into()))
        .await?;
    let in_flight = latest(&database, "api").await?;
    records.record_node_pushed(&api, 1, THIRD).await?;
    let still_open = latest(&database, "api").await?;

    // Assert
    assert_eq!([again_pushed, again_open], [APPLIED; 2]);
    assert_eq!(
        (still_pushed.state, still_pushed.pushed_commit.as_deref()),
        (NodePullRequestState::Pushed, Some(SECOND))
    );
    assert_eq!(
        (
            in_flight.state,
            in_flight.intended_commit.as_deref(),
            in_flight.pushed_commit.as_deref()
        ),
        (NodePullRequestState::Open, Some(THIRD), Some(SECOND)),
        "the pushed commit stays the lease until the new push lands"
    );
    assert_eq!(
        (
            still_open.state,
            still_open.pushed_commit.as_deref(),
            still_open.display_id.as_deref()
        ),
        (NodePullRequestState::Open, Some(THIRD), Some("#4"))
    );

    Ok(())
}

#[tokio::test]
async fn a_lookup_that_finds_a_closed_pull_request_records_it_closed_for_good()
-> Result<(), DbError> {
    // Arrange: the host created a pull request and stopped before recording
    // it; the user then closed it.
    let database = session_database().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    records
        .begin_node_publish(&intent("api", FIRST), None)
        .await?;
    records.record_node_pushed(&api, 1, FIRST).await?;

    // Act
    let recorded = records
        .record_node_pull_request_found(&api, 1, &found("#12"), NodePullRequestState::Closed)
        .await?;
    let republished = records
        .begin_node_publish(&intent("api", SECOND), Some(FIRST.into()))
        .await?;
    let reopened = records
        .record_node_pull_request_found(&api, 1, &found("#14"), NodePullRequestState::Open)
        .await?;
    let pushed = records.record_node_pushed(&api, 1, FIRST).await?;

    // Assert
    assert_eq!(recorded, APPLIED);
    assert_eq!(
        [republished, reopened, pushed],
        [refused(NodePullRequestState::Closed); 3]
    );
    assert_eq!(
        latest(&database, "api").await?.display_id.as_deref(),
        Some("#12")
    );

    Ok(())
}

/// `intent` for generation `generation`.
fn intent_at(worktree_id: &str, commit: &str, generation: u32) -> NodePublishIntent {
    NodePublishIntent {
        generation,
        ..intent(worktree_id, commit)
    }
}

/// A session whose worktree `api` pushed [`FIRST`] in generation 1, whose
/// pull request #1 the user then closed.
async fn closed_first_generation() -> Result<Database, DbError> {
    let database = session_database().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    records
        .begin_node_publish(&intent("api", FIRST), None)
        .await?;
    records.record_node_pushed(&api, 1, FIRST).await?;
    records
        .record_node_pull_request_found(&api, 1, &found("#1"), NodePullRequestState::Open)
        .await?;
    records
        .record_node_pull_request_finished(&api, 1, NodePullRequestState::Closed)
        .await?;

    Ok(database)
}

#[tokio::test]
async fn a_new_attempt_after_a_final_pull_request_opens_the_next_generation() -> Result<(), DbError>
{
    // Arrange: a retried node keeps its worktree identity.
    let database = session_database().await?;
    let records = database.node_pull_requests();

    // Act
    let skipped = records
        .begin_node_publish(&intent_at("api", FIRST, 2), None)
        .await?;
    records
        .begin_node_publish(&intent("api", FIRST), None)
        .await?;
    let while_open = records
        .begin_node_publish(&intent_at("api", SECOND, 2), None)
        .await?;
    let closed = closed_first_generation().await?;
    let closed_records = closed.node_pull_requests();
    let next = closed_records
        .begin_node_publish(&intent_at("api", SECOND, 2), None)
        .await?;
    let second = latest(&closed, "api").await?;
    let listed = closed_records.list_node_pull_requests("session").await?;

    // Assert
    assert_eq!(skipped, NodePublishTransition::Refused(None));
    assert_eq!(while_open, refused(NodePullRequestState::Publishing));
    assert_eq!(next, APPLIED);
    assert_eq!(
        (
            second.generation,
            second.state,
            second.intended_commit.as_deref(),
            second.pushed_commit.as_deref(),
        ),
        (
            2,
            NodePullRequestState::Publishing,
            Some(SECOND),
            Some(FIRST)
        ),
        "the remote branch still holds the first generation's commit"
    );
    assert_eq!(
        listed
            .iter()
            .map(|record| (record.generation, record.state))
            .collect::<Vec<_>>(),
        [(2, NodePullRequestState::Publishing)],
        "only the latest generation is listed"
    );

    Ok(())
}

#[tokio::test]
async fn each_generation_reads_back_on_its_own() -> Result<(), DbError> {
    // Arrange
    let database = closed_first_generation().await?;
    let records = database.node_pull_requests();
    records
        .begin_node_publish(&intent_at("api", SECOND, 2), None)
        .await?;
    let api = worktree("api");

    // Act
    let generations = [
        records.load_node_pull_request_generation(&api, 1).await?,
        records.load_node_pull_request_generation(&api, 2).await?,
        records.load_node_pull_request_generation(&api, 3).await?,
        records
            .load_node_pull_request_generation(&worktree("ui"), 1)
            .await?,
    ]
    .map(|record| record.map(|record| (record.generation, record.state, record.intended_commit)));

    // Assert
    assert_eq!(
        generations,
        [
            Some((1, NodePullRequestState::Closed, Some(FIRST.to_string()))),
            Some((
                2,
                NodePullRequestState::Publishing,
                Some(SECOND.to_string())
            )),
            None,
            None,
        ]
    );

    Ok(())
}

#[tokio::test]
async fn every_generations_pull_request_is_listed_for_its_own_worktree_only() -> Result<(), DbError>
{
    // Arrange: `api` closed #1, then opened #4 in generation 2, then began
    // generation 3 after #4 merged; `ui` opened #2.
    let database = closed_first_generation().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    let ui = worktree("ui");
    records
        .begin_node_publish(&intent_at("api", SECOND, 2), None)
        .await?;
    records.record_node_pushed(&api, 2, SECOND).await?;
    records
        .record_node_pull_request_found(&api, 2, &found("#4"), NodePullRequestState::Open)
        .await?;
    records
        .record_node_pull_request_finished(&api, 2, NodePullRequestState::Merged)
        .await?;
    records
        .begin_node_publish(&intent_at("api", THIRD, 3), None)
        .await?;
    records
        .begin_node_publish(&intent("ui", FIRST), None)
        .await?;
    records.record_node_pushed(&ui, 1, FIRST).await?;
    records
        .record_node_pull_request_found(&ui, 1, &found("#2"), NodePullRequestState::Open)
        .await?;

    // Act
    let listed = [
        records.list_node_pull_request_display_ids(&api).await?,
        records.list_node_pull_request_display_ids(&ui).await?,
        records
            .list_node_pull_request_display_ids(&worktree("docs"))
            .await?,
    ];

    // Assert
    assert_eq!(
        listed,
        [
            vec![(1, "#1".to_string()), (2, "#4".to_string())],
            vec![(1, "#2".to_string())],
            Vec::new(),
        ]
    );

    Ok(())
}

#[tokio::test]
async fn a_next_generation_pushes_against_the_commit_the_last_one_left() -> Result<(), DbError> {
    // Arrange: the host pushed SECOND under the carried lease, then stopped
    // before recording it; after the restart the lease on FIRST is refused.
    let database = closed_first_generation().await?;
    let records = database.node_pull_requests();
    records
        .begin_node_publish(&intent_at("api", SECOND, 2), None)
        .await?;
    let lease = latest(&database, "api").await?.pushed_commit;

    // Act
    let refused_with = |expected, remote_head| {
        NodePushNext::after_remote_read(NodeRemoteRead {
            expected,
            intent_present: true,
            intended: SECOND,
            predecessor: None,
            reason: NodeRemoteReadReason::LeaseRefused { retried: false },
            remote_head,
        })
    };
    let recovery = refused_with(lease.as_deref(), Some(SECOND));
    let pushed = records
        .record_node_pushed(&worktree("api"), 2, SECOND)
        .await?;

    // Assert
    assert_eq!(lease.as_deref(), Some(FIRST));
    assert_eq!(
        refused_with(None, lease.as_deref()),
        NodePushNext::Stop(NodePublishProblem::ForeignRemoteBranch),
        "pushing with no lease would be refused and read as foreign"
    );
    assert_eq!(recovery, NodePushNext::RecordPushed);
    assert_eq!(pushed, APPLIED);

    Ok(())
}

#[tokio::test]
async fn a_late_write_about_an_earlier_generation_changes_nothing() -> Result<(), DbError> {
    // Arrange: generation 2 is open as #2 while answers about generation 1
    // arrive late.
    let database = closed_first_generation().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    records
        .begin_node_publish(&intent_at("api", SECOND, 2), None)
        .await?;
    records.record_node_pushed(&api, 2, SECOND).await?;

    // Act
    let found_late = records
        .record_node_pull_request_found(&api, 1, &found("#1"), NodePullRequestState::Open)
        .await?;
    records
        .record_node_pull_request_found(&api, 2, &found("#2"), NodePullRequestState::Open)
        .await?;
    let late = [
        records
            .begin_node_publish(&intent("api", THIRD), Some(FIRST.into()))
            .await?,
        records.record_node_pushed(&api, 1, FIRST).await?,
        records
            .record_node_pull_request_finished(&api, 1, NodePullRequestState::Closed)
            .await?,
    ];
    let problem_late = records
        .record_node_publish_problem(&api, 1, Some("late".into()))
        .await?;
    let current = latest(&database, "api").await?;

    // Assert
    assert_eq!(found_late, refused(NodePullRequestState::Pushed));
    assert_eq!(late, [refused(NodePullRequestState::Open); 3]);
    assert!(!problem_late);
    assert_eq!(
        (
            current.generation,
            current.state,
            current.display_id.as_deref(),
            current.problem
        ),
        (2, NodePullRequestState::Open, Some("#2"), None)
    );

    Ok(())
}

#[tokio::test]
async fn transitions_start_only_from_their_own_state_and_bounded_fields() -> Result<(), DbError> {
    // Arrange
    let database = session_database().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    let missing = worktree("missing");
    let long = |max: usize| "x".repeat(max + 1);
    let too_long = [
        NodePullRequestFound {
            title: long(NODE_PULL_REQUEST_TITLE_MAX_CHARS),
            ..found("#1")
        },
        NodePullRequestFound {
            web_url: long(NODE_PULL_REQUEST_URL_MAX_CHARS),
            ..found("#1")
        },
        NodePullRequestFound {
            display_id: long(NODE_PULL_REQUEST_DISPLAY_ID_MAX_CHARS),
            ..found("#1")
        },
    ];

    // Act
    let before_any = [
        records.record_node_pushed(&missing, 1, FIRST).await?,
        records
            .record_node_pull_request_found(&missing, 1, &found("#1"), NodePullRequestState::Open)
            .await?,
        records
            .record_node_pull_request_finished(&missing, 1, NodePullRequestState::Merged)
            .await?,
    ];
    records
        .begin_node_publish(&intent("api", FIRST), None)
        .await?;
    let found_before_push = records
        .record_node_pull_request_found(&api, 1, &found("#1"), NodePullRequestState::Open)
        .await?;
    let finish_before_open = records
        .record_node_pull_request_finished(&api, 1, NodePullRequestState::Closed)
        .await?;
    records.record_node_pushed(&api, 1, FIRST).await?;
    let not_final = records
        .record_node_pull_request_finished(&api, 1, NodePullRequestState::Open)
        .await;
    let found_publishing = records
        .record_node_pull_request_found(&api, 1, &found("#1"), NodePullRequestState::Pushed)
        .await;
    let mut bounds = Vec::new();
    for found in &too_long {
        bounds.push(
            records
                .record_node_pull_request_found(&api, 1, found, NodePullRequestState::Open)
                .await,
        );
    }

    // Assert
    assert_eq!(before_any, [NodePublishTransition::Refused(None); 3]);
    assert_eq!(
        [found_before_push, finish_before_open],
        [refused(NodePullRequestState::Publishing); 2]
    );
    assert!(matches!(not_final, Err(DbError::InvalidData { .. })));
    assert!(matches!(found_publishing, Err(DbError::InvalidData { .. })));
    assert!(
        bounds
            .iter()
            .all(|bound| matches!(bound, Err(DbError::InvalidData { .. })))
    );
    assert_eq!(
        latest(&database, "api").await?.state,
        NodePullRequestState::Pushed
    );

    Ok(())
}

#[tokio::test]
async fn problems_are_bounded_kept_in_any_state_and_cleared_by_the_next_step() -> Result<(), DbError>
{
    // Arrange
    let database = session_database().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    records
        .begin_node_publish(&intent("api", FIRST), None)
        .await?;
    let longest = "x".repeat(NODE_PUBLISH_PROBLEM_MAX_CHARS);

    // Act
    let on_missing = records
        .record_node_publish_problem(&worktree("missing"), 1, Some("lost".into()))
        .await?;
    let too_long = records
        .record_node_publish_problem(&api, 1, Some(format!("{longest}x")))
        .await;
    let stored = records
        .record_node_publish_problem(&api, 1, Some(longest.clone()))
        .await?;
    let kept = latest(&database, "api").await?;
    records.record_node_pushed(&api, 1, FIRST).await?;
    let after_push = latest(&database, "api").await?;
    records
        .record_node_publish_problem(&api, 1, Some("forge sign-in failed".into()))
        .await?;
    records
        .record_node_pull_request_found(&api, 1, &found("#2"), NodePullRequestState::Open)
        .await?;
    let after_found = latest(&database, "api").await?;
    records
        .record_node_publish_problem(&api, 1, Some("someone else pushed".into()))
        .await?;
    let cleared = records.record_node_publish_problem(&api, 1, None).await?;
    let after_clear = latest(&database, "api").await?;

    // Assert
    assert!(!on_missing);
    assert!(matches!(too_long, Err(DbError::InvalidData { .. })));
    assert!(stored && cleared);
    assert_eq!(kept.problem, Some(longest));
    assert_eq!(
        [after_push.problem, after_found.problem, after_clear.problem],
        [None, None, None]
    );

    Ok(())
}

#[tokio::test]
async fn a_stacked_pull_request_names_its_base_worktree_in_its_own_session() -> Result<(), DbError>
{
    // Arrange
    let database = session_database().await?;
    let records = database.node_pull_requests();
    let mut stacked = intent("ui", FIRST);
    stacked.base_branch = "wt/session-api".into();
    stacked.base_worktree = Some(worktree("api"));
    let mut foreign = intent("docs", FIRST);
    foreign.base_worktree = Some(TaskWorktreeId {
        session_id: SessionId::from("other"),
        worktree_id: "api".into(),
    });

    // Act
    records.begin_node_publish(&stacked, None).await?;
    stacked.intended_commit = SECOND.into();
    let restacked = records
        .begin_node_publish(&stacked, Some(FIRST.into()))
        .await?;
    let refused_first = records.begin_node_publish(&foreign, None).await;
    let refused_again = records
        .begin_node_publish(&foreign, Some(FIRST.into()))
        .await;
    let listed = records.list_node_pull_requests("session").await?;

    // Assert
    assert!(matches!(refused_first, Err(DbError::InvalidData { .. })));
    assert!(matches!(refused_again, Err(DbError::InvalidData { .. })));
    assert_eq!(listed.len(), 1);
    assert_eq!(restacked, APPLIED);
    assert_eq!(listed[0].intended_commit.as_deref(), Some(SECOND));
    assert_eq!(listed[0].base_worktree, Some(worktree("api")));
    assert_eq!(listed[0].base_branch, "wt/session-api");

    Ok(())
}

/// Leaves, in the database at `path`, worktrees stopped before their push,
/// after it, and after their pull request opened.
async fn stop_at_each_step(path: &std::path::Path) -> Result<(), DbError> {
    let database = Database::open(path).await?;
    seed(&database).await?;
    let records = database.node_pull_requests();
    for worktree_id in ["landed", "absent", "moved", "opening", "open"] {
        records
            .begin_node_publish(&intent(worktree_id, FIRST), None)
            .await?;
    }
    for worktree_id in ["opening", "open"] {
        records
            .record_node_pushed(&worktree(worktree_id), 1, FIRST)
            .await?;
    }
    records
        .record_node_pull_request_found(
            &worktree("open"),
            1,
            &found("#7"),
            NodePullRequestState::Open,
        )
        .await?;

    Ok(())
}

#[tokio::test]
async fn a_host_reopening_the_database_resumes_each_step_of_the_idempotency_table()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange: worktrees stopped before their push, after it, and after the
    // pull request opened, and what each remote branch holds now.
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("agentty.db");
    stop_at_each_step(&path).await?;
    let database = Database::open(&path).await?;
    let records = database.node_pull_requests();
    let remote_heads = [
        ("landed", Some(FIRST)),
        ("absent", None),
        ("moved", Some(SECOND)),
    ];

    // Act: a lease refusal after the restart, decided by what the remote
    // holds now.
    let mut decisions = Vec::new();
    for (worktree_id, remote_head) in remote_heads {
        let decision = NodePushNext::after_remote_read(NodeRemoteRead {
            expected: None,
            intent_present: true,
            intended: FIRST,
            predecessor: None,
            reason: NodeRemoteReadReason::LeaseRefused { retried: false },
            remote_head,
        });
        let transition = match &decision {
            NodePushNext::RecordPushed => {
                records
                    .record_node_pushed(&worktree(worktree_id), 1, FIRST)
                    .await?
            }
            NodePushNext::Push { expected: None } => {
                records
                    .begin_node_publish(&intent(worktree_id, FIRST), Some(FIRST.into()))
                    .await?
            }
            _ => {
                records
                    .record_node_publish_problem(
                        &worktree(worktree_id),
                        1,
                        Some("someone else pushed the branch".into()),
                    )
                    .await?;
                APPLIED
            }
        };
        decisions.push((decision, transition));
    }
    // After the push, a lookup by source branch, closed ones included,
    // finds the pull request; a repeated record of it changes nothing.
    let adopted = records
        .record_node_pull_request_found(
            &worktree("opening"),
            1,
            &found("#8"),
            NodePullRequestState::Open,
        )
        .await?;
    let repeated = records
        .record_node_pull_request_found(
            &worktree("open"),
            1,
            &found("#9"),
            NodePullRequestState::Open,
        )
        .await?;

    // Assert
    assert_eq!(
        decisions,
        [
            (NodePushNext::RecordPushed, APPLIED),
            (NodePushNext::Push { expected: None }, APPLIED),
            (
                NodePushNext::Stop(NodePublishProblem::ForeignRemoteBranch),
                APPLIED
            ),
        ]
    );
    assert_eq!(adopted, APPLIED);
    assert_eq!(repeated, refused(NodePullRequestState::Open));
    let summary = |record: NodePullRequest| (record.state, record.problem, record.display_id);
    assert_eq!(
        summary(latest(&database, "landed").await?),
        (NodePullRequestState::Pushed, None, None)
    );
    assert_eq!(
        summary(latest(&database, "absent").await?),
        (NodePullRequestState::Publishing, None, None)
    );
    assert_eq!(
        summary(latest(&database, "moved").await?),
        (
            NodePullRequestState::Publishing,
            Some("someone else pushed the branch".into()),
            None
        )
    );
    assert_eq!(
        latest(&database, "opening").await?.display_id.as_deref(),
        Some("#8")
    );
    assert_eq!(
        latest(&database, "open").await?.display_id.as_deref(),
        Some("#7")
    );

    Ok(())
}

#[tokio::test]
async fn a_sessions_publish_decision_is_stored_replaced_and_dropped_with_it() -> Result<(), DbError>
{
    // Arrange
    let database = session_database().await?;
    let records = database.node_pull_requests();
    let decision = |is_enabled, decided_at| SessionNodePublish {
        session_id: SessionId::from("session"),
        remote_name: "origin".into(),
        repository_url: "https://github.com/owner/repo".into(),
        is_enabled,
        identity: is_enabled.then(|| CommitIdentity {
            name: "Ann Writer".into(),
            email: "ann@example.com".into(),
        }),
        decided_at,
    };

    // Act
    let before = records.load_session_node_publish("session").await?;
    records
        .record_session_node_publish(&decision(false, 10))
        .await?;
    let declined = records.load_session_node_publish("session").await?;
    records
        .record_session_node_publish(&decision(true, 20))
        .await?;
    let allowed = records.load_session_node_publish("session").await?;
    records
        .begin_node_publish(&intent("api", FIRST), None)
        .await?;
    database.sessions().delete_session("session").await?;
    let after_delete = records.load_session_node_publish("session").await?;
    let records_after_delete = records.list_node_pull_requests("session").await?;

    // Assert
    assert_eq!(before, None);
    assert_eq!(declined, Some(decision(false, 10)));
    assert_eq!(allowed, Some(decision(true, 20)));
    assert_eq!(after_delete, None);
    assert_eq!(records_after_delete, Vec::<NodePullRequest>::new());

    Ok(())
}

/// Moves generation `generation` of `worktree_id`, already begun with
/// `commit`, through its push to an open pull request.
async fn open_generation(
    database: &Database,
    worktree_id: &str,
    generation: u32,
    commit: &str,
) -> Result<(), DbError> {
    let records = database.node_pull_requests();
    let worktree = worktree(worktree_id);
    records
        .record_node_pushed(&worktree, generation, commit)
        .await?;
    records
        .record_node_pull_request_found(
            &worktree,
            generation,
            &found("#7"),
            NodePullRequestState::Open,
        )
        .await?;

    Ok(())
}

/// A session whose worktree `api` has an open pull request in generation 1.
async fn open_first_generation() -> Result<Database, DbError> {
    let database = session_database().await?;
    database
        .node_pull_requests()
        .begin_node_publish(&intent("api", FIRST), None)
        .await?;
    open_generation(&database, "api", 1, FIRST).await?;

    Ok(database)
}

fn status(summary: &str) -> NodePullRequestStatus {
    NodePullRequestStatus {
        is_draft: false,
        pushed_commit: Some(FIRST.into()),
        refreshed_at: 456,
        status_summary: Some(summary.into()),
    }
}

fn ledger(fix_attempt_count: u32, handled_keys: &[&str]) -> NodeFollowUpLedger {
    NodeFollowUpLedger {
        fix_attempt_count,
        handled_keys: handled_keys.iter().map(|key| (*key).to_string()).collect(),
    }
}

#[tokio::test]
async fn a_status_is_stored_only_on_the_latest_generation_while_open() -> Result<(), DbError> {
    // Arrange: `web` is only pushed and `api` is open.
    let database = open_first_generation().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    let web = worktree("web");
    records
        .begin_node_publish(&intent("web", FIRST), None)
        .await?;
    records.record_node_pushed(&web, 1, FIRST).await?;

    // Act
    let on_open = records
        .record_node_pull_request_status(&api, 1, &status("2 checks failed"))
        .await?;
    let on_pushed = records
        .record_node_pull_request_status(&web, 1, &status("pending"))
        .await?;
    let on_missing = records
        .record_node_pull_request_status(&api, 2, &status("pending"))
        .await?;
    let record = latest(&database, "api").await?;
    records
        .record_node_pull_request_finished(&api, 1, NodePullRequestState::Merged)
        .await?;
    let on_merged = records
        .record_node_pull_request_status(&api, 1, &status("passed"))
        .await?;

    // Assert
    assert!(on_open);
    assert!(!on_pushed);
    assert!(!on_missing);
    assert!(!on_merged);
    assert!(!record.is_draft);
    assert_eq!(record.last_refreshed_at, Some(456));
    assert_eq!(record.status_summary.as_deref(), Some("2 checks failed"));
    assert_eq!(
        latest(&database, "api").await?.status_summary.as_deref(),
        Some("2 checks failed")
    );
    assert_eq!(latest(&database, "web").await?.status_summary, None);

    Ok(())
}

#[tokio::test]
async fn a_status_read_of_another_commit_is_refused() -> Result<(), DbError> {
    // Arrange: `api` is open at `FIRST`, and a read describes `SECOND`.
    let database = open_first_generation().await?;
    let records = database.node_pull_requests();
    let other_commit = NodePullRequestStatus {
        pushed_commit: Some(SECOND.into()),
        ..status("checks passed")
    };

    // Act
    let stored = records
        .record_node_pull_request_status(&worktree("api"), 1, &other_commit)
        .await?;

    // Assert
    assert!(!stored);
    assert_eq!(latest(&database, "api").await?.status_summary, None);

    Ok(())
}

#[tokio::test]
async fn a_stack_number_is_stored_only_on_the_latest_generation_while_open() -> Result<(), DbError>
{
    // Arrange: `web` is only pushed and `api` is open.
    let database = open_first_generation().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    let web = worktree("web");
    records
        .begin_node_publish(&intent("web", FIRST), None)
        .await?;
    records.record_node_pushed(&web, 1, FIRST).await?;

    // Act
    let on_open = records
        .record_node_pull_request_stack(&api, 1, Some(7))
        .await?;
    let stacked = latest(&database, "api").await?.stack_number;
    let cleared = records
        .record_node_pull_request_stack(&api, 1, None)
        .await?;
    let after_clear = latest(&database, "api").await?.stack_number;
    let on_pushed = records
        .record_node_pull_request_stack(&web, 1, Some(7))
        .await?;
    let on_missing = records
        .record_node_pull_request_stack(&api, 2, Some(7))
        .await?;
    records
        .record_node_pull_request_stack(&api, 1, Some(8))
        .await?;
    records
        .record_node_pull_request_finished(&api, 1, NodePullRequestState::Closed)
        .await?;
    let on_closed = records
        .record_node_pull_request_stack(&api, 1, Some(9))
        .await?;

    // Assert
    assert!(on_open);
    assert_eq!(stacked, Some(7));
    assert!(cleared);
    assert_eq!(after_clear, None);
    assert!(!on_pushed);
    assert!(!on_missing);
    assert!(!on_closed);
    assert_eq!(latest(&database, "api").await?.stack_number, Some(8));
    assert_eq!(latest(&database, "web").await?.stack_number, None);

    Ok(())
}

#[tokio::test]
async fn a_late_stack_link_of_an_earlier_generation_leaves_the_next_alone() -> Result<(), DbError> {
    // Arrange: generation 1 closed and generation 2 is open.
    let database = closed_first_generation().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    records
        .begin_node_publish(&intent_at("api", SECOND, 2), None)
        .await?;
    open_generation(&database, "api", 2, SECOND).await?;

    // Act
    let late = records
        .record_node_pull_request_stack(&api, 1, Some(7))
        .await?;

    // Assert
    assert!(!late);
    assert_eq!(latest(&database, "api").await?.stack_number, None);
    let first = records
        .load_node_pull_request_generation(&api, 1)
        .await?
        .map(|record| record.stack_number);
    assert_eq!(first, Some(None));

    Ok(())
}

#[tokio::test]
async fn a_stack_number_of_zero_or_past_signed_64_bits_is_invalid() -> Result<(), DbError> {
    // Arrange
    let database = open_first_generation().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");

    for number in [0, u64::MAX] {
        // Act
        let stored = records
            .record_node_pull_request_stack(&api, 1, Some(number))
            .await;

        // Assert
        assert!(
            matches!(stored, Err(DbError::InvalidData { .. })),
            "{number}: {stored:?}"
        );
    }
    assert_eq!(latest(&database, "api").await?.stack_number, None);

    Ok(())
}

#[tokio::test]
async fn a_late_poll_or_follow_up_of_an_earlier_generation_leaves_the_next_alone()
-> Result<(), DbError> {
    // Arrange: generation 1 closed and generation 2 is open.
    let database = closed_first_generation().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    records
        .begin_node_publish(&intent_at("api", SECOND, 2), None)
        .await?;
    open_generation(&database, "api", 2, SECOND).await?;

    // Act
    let late_status = records
        .record_node_pull_request_status(&api, 1, &status("stale"))
        .await?;
    let late_follow_up = records
        .record_node_follow_up(&api, 1, &ledger(0, &[]), &ledger(1, &["ci:build"]))
        .await?;
    let first = records.load_node_follow_up(&api, 1).await?;
    let second = records.load_node_follow_up(&api, 2).await?;

    // Assert
    assert!(!late_status);
    assert!(!late_follow_up);
    assert_eq!(first, Some(NodeFollowUpLedger::default()));
    assert_eq!(second, Some(NodeFollowUpLedger::default()));
    assert_eq!(latest(&database, "api").await?.status_summary, None);

    Ok(())
}

#[tokio::test]
async fn a_follow_up_moves_only_from_the_ledger_its_caller_read() -> Result<(), DbError> {
    // Arrange: two reducers read the same empty ledger.
    let database = open_first_generation().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    let read = records
        .load_node_follow_up(&api, 1)
        .await?
        .unwrap_or_default();

    // Act
    let first = records
        .record_node_follow_up(&api, 1, &read, &ledger(1, &["ci:build"]))
        .await?;
    let second = records
        .record_node_follow_up(&api, 1, &read, &ledger(1, &["ci:lint"]))
        .await?;
    let after_race = records.load_node_follow_up(&api, 1).await?;
    let next = records
        .record_node_follow_up(
            &api,
            1,
            &ledger(1, &["ci:build"]),
            &ledger(2, &["ci:build", "review:3"]),
        )
        .await?;
    let missing = records.load_node_follow_up(&api, 2).await?;

    // Assert
    assert!(first);
    assert!(!second, "the second reducer read a ledger that moved");
    assert_eq!(after_race, Some(ledger(1, &["ci:build"])));
    assert!(next);
    assert_eq!(
        records.load_node_follow_up(&api, 1).await?,
        Some(ledger(2, &["ci:build", "review:3"]))
    );
    assert_eq!(missing, None);

    Ok(())
}

#[tokio::test]
async fn a_follow_up_is_recorded_only_while_its_generation_is_open() -> Result<(), DbError> {
    // Arrange
    let database = session_database().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    records
        .begin_node_publish(&intent("api", FIRST), None)
        .await?;
    records.record_node_pushed(&api, 1, FIRST).await?;

    // Act
    let on_pushed = records
        .record_node_follow_up(&api, 1, &ledger(0, &[]), &ledger(1, &[]))
        .await?;

    // Assert
    assert!(!on_pushed);
    assert_eq!(
        records.load_node_follow_up(&api, 1).await?,
        Some(NodeFollowUpLedger::default())
    );

    Ok(())
}

#[tokio::test]
async fn statuses_and_ledgers_are_bounded() -> Result<(), DbError> {
    // Arrange
    let database = open_first_generation().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    let longest_summary = "s".repeat(NODE_PULL_REQUEST_STATUS_MAX_CHARS);
    let long_summary = "s".repeat(NODE_PULL_REQUEST_STATUS_MAX_CHARS + 1);
    let longest_key = "k".repeat(NODE_FOLLOW_UP_KEY_MAX_CHARS);
    let long_key = "k".repeat(NODE_FOLLOW_UP_KEY_MAX_CHARS + 1);
    let most_keys = (0..NODE_FOLLOW_UP_KEYS_MAX)
        .map(|index| format!("ci:{index}"))
        .collect::<Vec<_>>();
    let too_many_keys = (0..=NODE_FOLLOW_UP_KEYS_MAX)
        .map(|index| format!("ci:{index}"))
        .collect::<Vec<_>>();
    let empty = NodeFollowUpLedger::default();

    // Act
    let longest_stored = records
        .record_node_pull_request_status(&api, 1, &status(&longest_summary))
        .await?;
    let too_long_summary = records
        .record_node_pull_request_status(&api, 1, &status(&long_summary))
        .await;
    let too_long_key = records
        .record_node_follow_up(&api, 1, &empty, &ledger(1, &[long_key.as_str()]))
        .await;
    let too_many = records
        .record_node_follow_up(
            &api,
            1,
            &empty,
            &NodeFollowUpLedger {
                fix_attempt_count: 1,
                handled_keys: too_many_keys,
            },
        )
        .await;
    let mut bounded_keys = most_keys;
    bounded_keys[0] = longest_key;
    let bounded = NodeFollowUpLedger {
        fix_attempt_count: 1,
        handled_keys: bounded_keys,
    };
    let most_stored = records
        .record_node_follow_up(&api, 1, &empty, &bounded)
        .await?;

    // Assert
    assert!(longest_stored);
    assert!(matches!(too_long_summary, Err(DbError::InvalidData { .. })));
    assert!(matches!(too_long_key, Err(DbError::InvalidData { .. })));
    assert!(matches!(too_many, Err(DbError::InvalidData { .. })));
    assert!(most_stored);
    assert_eq!(records.load_node_follow_up(&api, 1).await?, Some(bounded));
    assert_eq!(
        latest(&database, "api").await?.status_summary,
        Some(longest_summary)
    );

    Ok(())
}

#[tokio::test]
async fn stored_keys_that_are_not_a_json_array_of_strings_are_invalid() -> Result<(), DbError> {
    // Arrange
    let database = open_first_generation().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    let mut loaded = Vec::new();

    // Act
    for stored in ["{}", "[1]"] {
        sqlx::query("UPDATE node_pull_request SET handled_keys = ?")
            .bind(stored)
            .execute(database.pool())
            .await?;
        loaded.push(records.load_node_follow_up(&api, 1).await);
    }

    // Assert
    for (stored, loaded) in ["{}", "[1]"].iter().zip(loaded) {
        assert!(
            matches!(loaded, Err(DbError::InvalidData { .. })),
            "stored {stored} must be invalid"
        );
    }

    Ok(())
}

#[tokio::test]
async fn an_older_read_never_replaces_a_newer_status() -> Result<(), DbError> {
    // Arrange: a poll read the pull request as a draft at 400, then a
    // mark-ready stored it as ready at 456.
    let database = open_first_generation().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    records
        .record_node_pull_request_status(&api, 1, &status("passed"))
        .await?;
    let late = NodePullRequestStatus {
        is_draft: true,
        pushed_commit: Some(FIRST.into()),
        refreshed_at: 400,
        status_summary: Some("pending".into()),
    };
    let same_time = NodePullRequestStatus {
        is_draft: false,
        pushed_commit: Some(FIRST.into()),
        refreshed_at: 456,
        status_summary: Some("passed again".into()),
    };

    // Act
    let late_stored = records
        .record_node_pull_request_status(&api, 1, &late)
        .await?;
    let after_late = latest(&database, "api").await?;
    let same_time_stored = records
        .record_node_pull_request_status(&api, 1, &same_time)
        .await?;

    // Assert
    assert!(!late_stored, "an older read is refused");
    assert!(!after_late.is_draft);
    assert_eq!(after_late.last_refreshed_at, Some(456));
    assert_eq!(after_late.status_summary.as_deref(), Some("passed"));
    assert!(same_time_stored, "a read at the same time is stored");
    assert_eq!(
        latest(&database, "api").await?.status_summary.as_deref(),
        Some("passed again")
    );

    Ok(())
}

#[tokio::test]
async fn bounds_count_characters_not_bytes() -> Result<(), DbError> {
    // Arrange: each `é` is two bytes.
    let database = open_first_generation().await?;
    let records = database.node_pull_requests();
    let api = worktree("api");
    let longest_summary = "é".repeat(NODE_PULL_REQUEST_STATUS_MAX_CHARS);
    let long_summary = "é".repeat(NODE_PULL_REQUEST_STATUS_MAX_CHARS + 1);
    let longest_key = "é".repeat(NODE_FOLLOW_UP_KEY_MAX_CHARS);
    let long_key = "é".repeat(NODE_FOLLOW_UP_KEY_MAX_CHARS + 1);
    let empty = NodeFollowUpLedger::default();

    // Act
    let longest_summary_stored = records
        .record_node_pull_request_status(&api, 1, &status(&longest_summary))
        .await?;
    let long_summary_stored = records
        .record_node_pull_request_status(&api, 1, &status(&long_summary))
        .await;
    let long_key_stored = records
        .record_node_follow_up(&api, 1, &empty, &ledger(1, &[long_key.as_str()]))
        .await;
    let longest_key_stored = records
        .record_node_follow_up(&api, 1, &empty, &ledger(1, &[longest_key.as_str()]))
        .await?;

    // Assert
    assert!(longest_summary_stored);
    assert!(matches!(
        long_summary_stored,
        Err(DbError::InvalidData { .. })
    ));
    assert!(matches!(long_key_stored, Err(DbError::InvalidData { .. })));
    assert!(longest_key_stored);
    assert_eq!(
        latest(&database, "api").await?.status_summary,
        Some(longest_summary)
    );
    assert_eq!(
        records.load_node_follow_up(&api, 1).await?,
        Some(ledger(1, &[longest_key.as_str()]))
    );

    Ok(())
}

#[tokio::test]
async fn a_commit_identity_git_would_not_write_as_given_is_refused() -> Result<(), DbError> {
    // Arrange
    let database = session_database().await?;
    let records = database.node_pull_requests();
    let decision = |name: &str, email: &str| SessionNodePublish {
        session_id: SessionId::from("session"),
        remote_name: "origin".into(),
        repository_url: "https://github.com/owner/repo".into(),
        is_enabled: true,
        identity: Some(CommitIdentity {
            name: name.into(),
            email: email.into(),
        }),
        decided_at: 1,
    };
    let long = "a".repeat(COMMIT_IDENTITY_MAX_CHARS + 1);
    let cases = [
        decision("", "ann@example.com"),
        decision(" Ann", "ann@example.com"),
        decision("Ann <ann@evil.example>", "ann@example.com"),
        decision("Ann", "ann@example.com>"),
        decision("Ann Writer Jr.", "ann@example.com"),
        decision("Ann", ".ann@example.com"),
        decision("'Ann", "ann@example.com"),
        decision("Ann\nWriter", "ann@example.com"),
        decision(&long, "ann@example.com"),
    ];

    for case in cases {
        // Act
        let recorded = records.record_session_node_publish(&case).await;

        // Assert
        assert!(
            matches!(recorded, Err(DbError::InvalidData { .. })),
            "{:?}",
            case.identity
        );
    }
    assert_eq!(records.load_session_node_publish("session").await?, None);

    Ok(())
}
