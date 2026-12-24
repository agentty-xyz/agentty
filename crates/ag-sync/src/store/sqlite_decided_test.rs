//! What a file keeps of recorded decisions: what the migration that added them
//! copies from a file that holds answers already, and what outlives the store.

use std::path::Path;

use ag_sync_types::decision_record::{DecisionBasis, DecisionRecord};
use ag_sync_types::human_input::{Forecast, Kind, Level, Topic, When};
use sqlx::AssertSqlSafe;

use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::earlier_decision::{Compared, EarlierQuery};
use crate::domain::notice::{DigestKey, Notice, NoticeChange, NoticeEnding};
use crate::domain::refusal::SyncError;
use crate::notice::NoticeOutcome;
use crate::service::test_support::{OWNER, octocat};
use crate::store::Store;
use crate::store::contract::change_decision_test::{
    a_change_that_cannot_file_its_follow_up_is_not_kept, done_with_a_decision,
};
use crate::store::contract::human_input_test::{record, set, task_with};
use crate::store::contract::recorded_decision_test::{
    EVERY, a_copied_answer_ends_when_a_person_answers_again,
    a_copied_answer_ends_when_its_question_changes, answers_of_the_first_task, settled_task,
};
use crate::store::contract::support_test::{TestResult, key, seed};
use crate::store::sqlite::{SqliteError, SqliteStore};

/// Returns a likely question about `topic`.
fn asking(topic: Option<Topic>) -> Forecast {
    Forecast {
        kind: Some(Kind::Approval),
        level: Level::Likely,
        what: Some("Land \"it\"?".to_owned()),
        topic,
        when: Some(When::MidWork),
    }
}

/// Runs `statements` on `store`'s file.
async fn run(store: &SqliteStore, statements: &[&'static str]) -> TestResult {
    for statement in statements {
        sqlx::query(AssertSqlSafe(*statement))
            .execute(&store.pool)
            .await
            .map_err(SqliteError::from)?;
    }

    Ok(())
}

/// Returns the rows that held answers before the migration, as text.
async fn held(store: &SqliteStore) -> TestResult<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT json_array(number, human_input, human_input_recorded, updated_at_ms, status) FROM \
         task UNION ALL SELECT json_array(seq, kind, body, actor, at_ms) FROM event UNION ALL \
         SELECT decision FROM decision ORDER BY 1",
    )
    .fetch_all(&store.pool)
    .await
    .map_err(SqliteError::from)?)
}

/// Opens the store over the file at `path`, taken back to the version before
/// decisions were kept, with the rows it held then.
async fn before_decisions(path: &Path) -> TestResult<Vec<String>> {
    let store = SqliteStore::open(path).await?;
    seed(&store).await?;
    for topic in [None, None, Some(Topic::Merge), None, None] {
        store
            .create_task(&key()?, task_with("Asked", &asking(topic))?)
            .await?;
    }
    record(&store, 1, "No", 5).await?;
    record(&store, 1, "Yes,\n\"now\"", 6).await?;
    record(&store, 2, "Older", 5).await?;
    set(
        &store,
        2,
        (
            None,
            Forecast {
                level: Level::Certain,
                ..asking(None)
            },
        ),
        9,
    )
    .await?;
    store
        .set_decision(
            &key()?,
            (Topic::Merge, "Land it"),
            &octocat(),
            TEST_NOW_MS + 6,
        )
        .await?;
    record(&store, 4, "Gone", 5).await?;
    set(&store, 4, (None, Forecast::none()), 5).await?;
    run(
        &store,
        &[
            "DROP TABLE decision_record",
            "DROP TABLE decision_digest",
            "ALTER TABLE task DROP COLUMN decided_seq",
            "ALTER TABLE project DROP COLUMN agents_decide",
            "DELETE FROM _sqlx_migrations WHERE version = 14",
        ],
    )
    .await?;
    let rows = held(&store).await?;
    store.pool.close().await;

    Ok(rows)
}

#[tokio::test]
async fn the_migration_copies_the_current_answers_of_people_and_changes_nothing_else() -> TestResult
{
    // Arrange: an answer no older than its forecast, an older one, a standing
    // decision's, one to a forecast that asks nothing any more, and none.
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let before = before_decisions(&path).await?;

    // Act
    let store = SqliteStore::open(&path).await?;
    let after = held(&store).await?;
    let decisions = store.decision_records(&key()?, EVERY).await?;
    let mut settling = Vec::new();
    for number in 1..=5 {
        settling.push(
            store
                .task(&key()?, number, None)
                .await?
                .entry
                .task
                .decided_seq,
        );
    }
    let project = store.find_project(OWNER, &key()?.project.key).await?;

    // Assert
    assert_eq!(
        after, before,
        "no answer, event, or standing decision changes"
    );
    let seq = decisions.first().map_or(0, |decision| decision.seq);
    assert_eq!(
        decisions,
        [DecisionRecord {
            at_ms: TEST_NOW_MS + 6,
            basis: DecisionBasis::Person,
            by_github_id: None,
            by_login: "octocat".to_owned(),
            choice: "Yes,\n\"now\"".to_owned(),
            ended_seq: None,
            options: Vec::new(),
            question: "Land \"it\"?".to_owned(),
            reason: None,
            seq,
            session: None,
            source_seq: None,
            task: Some(1),
            topic: None,
            undo: None,
        }]
    );
    let events = store.changes(&key()?, seq - 1, 1).await?.events;
    assert_eq!(
        events.first().and_then(|event| event.body.as_deref()),
        Some("Yes,\n\"now\""),
        "the latest answer's event names the decision"
    );
    assert_eq!(settling, [Some(seq), None, None, None, None]);
    assert_eq!(project.map(|project| project.agents_decide), Some(true));

    Ok(())
}

#[tokio::test]
async fn a_question_with_a_copied_answer_changes_and_ends_it() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    before_decisions(&path).await?;
    let store = SqliteStore::open(&path).await?;
    let copied = answers_of_the_first_task(&store).await?.remove(0);

    // Act and assert
    a_copied_answer_ends_when_its_question_changes(&store, copied).await
}

#[tokio::test]
async fn a_question_with_a_copied_answer_is_answered_again_and_ends_it() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    before_decisions(&path).await?;
    let store = SqliteStore::open(&path).await?;
    let copied = answers_of_the_first_task(&store).await?.remove(0);

    // Act and assert
    a_copied_answer_ends_when_a_person_answers_again(&store, copied).await
}

#[tokio::test]
async fn decisions_vectors_digests_and_the_switch_outlive_the_store_over_a_file() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    let decided = settled_task(&store).await?;
    let digest = DigestKey {
        through_seq: decided.seq,
    };
    let waiting = store
        .pending_decision_embeddings("test-model@1", None, 1)
        .await?
        .remove(0);
    store
        .store_decision_embedding(&waiting, "test-model@1", &[0.5, -1.0])
        .await?;
    store
        .insert_decision_digest(&key()?, digest, 700, 100)
        .await?;
    let ending = NoticeEnding::Answered(NoticeOutcome::NoAddress);
    store
        .change_decision_digest(&key()?, digest, NoticeChange::End(ending), 800)
        .await?;
    store
        .set_agents_decide(&key()?, false, &octocat(), TEST_NOW_MS)
        .await?;
    store.pool.close().await;

    // Act
    let reopened = SqliteStore::open(&path).await?;
    let decisions = reopened.decision_records(&key()?, EVERY).await?;
    let compared = reopened
        .earlier_decisions(&key()?, EarlierQuery::new(2, Some("test-model@1"), 0))
        .await?;
    let digests = reopened.decision_digests(&key()?).await?;
    let task = reopened.task(&key()?, 1, None).await?.entry.task;
    let project = reopened.find_project(OWNER, &key()?.project.key).await?;

    // Assert
    assert_eq!(task.decided_seq, Some(decided.seq));
    assert_eq!(
        compared,
        [Compared {
            decision: decided.clone(),
            vector: Some(vec![0.5, -1.0]),
        }]
    );
    assert_eq!(decisions, [decided]);
    assert_eq!(
        digests.first().copied(),
        Notice::new(digest, 700, 100).ended(ending, 800)
    );
    assert_eq!(project.map(|project| project.agents_decide), Some(false));

    Ok(())
}

#[tokio::test]
async fn a_change_whose_follow_up_the_file_refuses_is_not_kept() -> TestResult {
    // Arrange
    let store = SqliteStore::open(Path::new(":memory:")).await?;
    let decided = done_with_a_decision(&store).await?;
    run(
        &store,
        &[
            "CREATE TRIGGER no_more_tasks BEFORE INSERT ON task WHEN NEW.number > 1 BEGIN SELECT \
             RAISE(ABORT, 'full'); END",
        ],
    )
    .await?;

    // Act and assert
    a_change_that_cannot_file_its_follow_up_is_not_kept(&store, decided).await
}
