//! Node pull request records move only forward, each transition once and
//! only from what the caller read, and a host reopening the database after
//! any step resumes from where it stood.

use std::sync::Arc;

use ag_session::{
    ForgeKind, NodePublishProblem, NodePullRequest, NodePullRequestState, NodePushNext,
    NodeRemoteRead, NodeRemoteReadReason, SessionId, SessionNodePublish, TaskWorktreeId,
};
use ag_store::{
    Database, DbError, NODE_PUBLISH_PROBLEM_MAX_CHARS, NODE_PULL_REQUEST_DISPLAY_ID_MAX_CHARS,
    NODE_PULL_REQUEST_TITLE_MAX_CHARS, NODE_PULL_REQUEST_URL_MAX_CHARS, NodePublishIntent,
    NodePublishTransition, NodePullRequestFound,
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
