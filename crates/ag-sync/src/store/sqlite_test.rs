//! The store contract against the `SQLite` store, over a file of its own per
//! scenario, and the behavior only a file has.

use std::path::Path;

use ag_sync_types::model::{Blocked, MemberRole, TaskKind, Wait};
use ag_sync_types::review::{Lens, Report, Schedule};
use ag_sync_types::worker::{MemoryPressure, WorkerReport};
use futures_util::future::join_all;
use tempfile::TempDir;

use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::activity;
use crate::domain::notice::{
    ClosureKey, Notice, NoticeChange, NoticeEnding, NoticeKey, NoticeStatus, StaleKey, WaitKey,
};
use crate::domain::project::{Project, ProjectId, ProjectKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::search::{Scope, SearchQuery, Semantic};
use crate::domain::secret::SecretHash;
use crate::domain::token::{NewToken, Token};
use crate::notice::NoticeOutcome;
use crate::service::test_support::{PROJECT_KEY, STRANGER, octocat};
use crate::store::contract::review_record_test::{finish_review, hold, seed_review};
use crate::store::contract::support_test::{
    Joinable, Noticed, OWNER, TestResult, at, claim, create_tasks, hold_first_task, key, new_task,
    owned, project, seed,
};
use crate::store::contract::{
    acceptance_test, agent_decision_test, block_test, call_test, change_decision_test,
    checkpoint_test, claim_release_test, claim_test, claim_worker_test, closing_check_test,
    closure_test, concurrency_test, decision_answer_test, decision_test, dependency_test,
    digest_test, earlier_decision_test, edit_test, embedding_test, empty_milestone_test,
    follow_up_test, funnel_test, human_input_test, invitation_test, joinable_scenarios, kind_test,
    leave_test, link_test, member_test, milestone_dependency_test, milestone_link_test,
    milestone_test, milestone_usage_test, notice_test, noticed_scenarios, other_claims_test,
    ownership_test, person_only_test, person_wait_test, project_test, pull_request_test,
    quota_test, recorded_decision_test, released_test, repair_test, repository_test, research_test,
    review_due_test, review_record_test, review_schedule_test, roadmap_test, roster_test,
    rule_test, scenarios, settle_test, stale_notice_test, status_test, task_test, task_time_test,
    token_test, undelivered_test, unfinished_test, usage_test, wait_test, work_test,
    work_time_test, worker_test,
};
use crate::store::sqlite::{SqliteError, SqliteStore, ledger};
use crate::store::{Seed, Store};

/// A store over a file in a directory of its own, which lives as long as the
/// fixture does.
pub(crate) struct Fixture {
    /// The store over the file.
    pub(crate) store: SqliteStore,
    /// Keeps the directory until the fixture is dropped.
    _directory: TempDir,
}

impl Fixture {
    /// Opens a store over a new file.
    pub(crate) async fn open() -> TestResult<Self> {
        let directory =
            tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
        let store = SqliteStore::open(&directory.path().join("sync.db")).await?;

        Ok(Self {
            store,
            _directory: directory,
        })
    }
}

/// Runs each scenario against a store over a fresh file.
macro_rules! on_sqlite {
    ($($module:ident::$scenario:ident),* $(,)?) => {$(
        #[tokio::test]
        async fn $scenario() -> TestResult {
            $module::$scenario(&Fixture::open().await?.store).await
        }
    )*};
}

scenarios!(on_sqlite);

#[async_trait::async_trait]
impl Joinable for SqliteStore {
    async fn join(&self, project: &ProjectId, member: u64) -> TestResult {
        let found = sqlx::query("SELECT key FROM project WHERE key = ?")
            .bind(project.key.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(SqliteError::from)?;
        if found.is_none() {
            return Err(Refusal::ProjectNotFound.into());
        }
        let github_id = i64::try_from(member).unwrap_or_default();
        sqlx::query(
            "INSERT OR REPLACE INTO member (project, github_id, added_at_ms, added_by, role) \
             VALUES (?, ?, 0, ?, ?)",
        )
        .bind(project.key.as_str())
        .bind(github_id)
        .bind(i64::try_from(project.owner).unwrap_or_default())
        .bind(serde_json::to_string(&MemberRole::Member).map_err(SqliteError::from)?)
        .execute(&self.pool)
        .await
        .map_err(SqliteError::from)?;

        Ok(())
    }

    async fn leave(&self, project: &ProjectId, member: u64) -> TestResult {
        sqlx::query("DELETE FROM member WHERE project = ? AND github_id = ?")
            .bind(project.key.as_str())
            .bind(i64::try_from(member).unwrap_or_default())
            .execute(&self.pool)
            .await
            .map_err(SqliteError::from)?;

        Ok(())
    }
}

joinable_scenarios!(on_sqlite);

#[async_trait::async_trait]
impl Noticed for SqliteStore {
    async fn notice(&self, project: &ProjectId, key: NoticeKey) -> TestResult<Option<Notice>> {
        let mut connection = self.pool.acquire().await.map_err(SqliteError::from)?;
        let ledger = ledger::load(&mut connection, project.key.as_str()).await?;

        Ok(ledger.and_then(|ledger| ledger.notices.get(&key).copied()))
    }

    async fn closure(
        &self,
        project: &ProjectId,
        key: ClosureKey,
    ) -> TestResult<Option<Notice<ClosureKey>>> {
        let mut connection = self.pool.acquire().await.map_err(SqliteError::from)?;
        let ledger = ledger::load(&mut connection, project.key.as_str()).await?;

        Ok(ledger.and_then(|ledger| ledger.closures.get(&key).copied()))
    }

    async fn stale_notice(
        &self,
        project: &ProjectId,
        key: StaleKey,
    ) -> TestResult<Option<Notice<StaleKey>>> {
        let mut connection = self.pool.acquire().await.map_err(SqliteError::from)?;
        let ledger = ledger::load(&mut connection, project.key.as_str()).await?;

        Ok(ledger.and_then(|ledger| ledger.stale_notices.get(&key).copied()))
    }

    async fn wait_notice(
        &self,
        project: &ProjectId,
        key: WaitKey,
    ) -> TestResult<Option<Notice<WaitKey>>> {
        let mut connection = self.pool.acquire().await.map_err(SqliteError::from)?;
        let ledger = ledger::load(&mut connection, project.key.as_str()).await?;

        Ok(ledger.and_then(|ledger| ledger.wait_notices.get(&key).copied()))
    }
}

noticed_scenarios!(on_sqlite);

/// The model the tests store vectors of.
const MODEL: &str = "test-model@1";

/// Returns the failure `result` is, which must be an internal one, as text.
fn failure<Value>(result: Result<Value, SyncError>) -> TestResult<String> {
    match result {
        Err(SyncError::Internal(error)) => Ok(error.to_string()),
        _ => Err(SyncError::Internal(
            "the call did not fail internally".into(),
        )),
    }
}

/// Stores `vector` as the vector of the task `number` of the project `acme`.
async fn embed(store: &SqliteStore, number: u64, vector: &[f32]) -> TestResult {
    let pending = store
        .pending_embeddings(MODEL, None, 100)
        .await?
        .into_iter()
        .find(|pending| pending.position.number == number)
        .ok_or_else(|| SyncError::Internal("the task is not waiting for a vector".into()))?;
    assert!(store.store_embedding(&pending, MODEL, vector).await?);

    Ok(())
}

#[tokio::test]
async fn a_quota_reads_the_projects_owned_and_those_created_that_day_alone() -> TestResult {
    // Arrange: projects made for another owner around the edges of a day,
    // and an old one the creator still owns.
    let fixture = Fixture::open().await?;
    let (from_ms, to_ms) = activity::day_of(at(0).now_ms);
    for (name, owner, created_at_ms) in [
        ("before", STRANGER, from_ms - 1),
        ("first", STRANGER, from_ms),
        ("last", STRANGER, to_ms - 1),
        ("after", STRANGER, to_ms),
        ("owned", OWNER, 0),
        ("both", OWNER, from_ms),
    ] {
        let made = Project {
            created_at_ms,
            id: owned(name, owner)?.project,
            ..project(name)?
        };
        fixture.store.create_project(made, Seed::default()).await?;
    }
    let mut connection = fixture
        .store
        .pool
        .acquire()
        .await
        .map_err(SqliteError::from)?;

    // Act
    let mut keys = ledger::creator_keys(&mut connection, OWNER, (from_ms, to_ms)).await?;
    keys.sort_unstable();

    // Assert
    assert_eq!(keys, ["both", "first", "last", "owned"]);

    Ok(())
}

#[tokio::test]
async fn sweeps_of_two_stores_on_one_file_file_one_check() -> TestResult {
    // Arrange: a store of its own for each process.
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let first = SqliteStore::open(&path).await?;
    let second = SqliteStore::open(&path).await?;

    // Act and Assert
    empty_milestone_test::sweeps_file_one_check([&first, &second]).await
}

#[tokio::test]
async fn a_file_is_migrated_once_and_reopened_without_loss() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("nested").join("sync.db");
    let store = SqliteStore::open(&path).await?;
    seed(&store).await?;
    create_tasks(&store, &["Login rate limit", "Release notes"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    embed(&store, 1, &[1.0, 0.0]).await?;
    embed(&store, 2, &[0.0, 1.0]).await?;
    store
        .create_token(NewToken {
            hash: SecretHash::of("ags_1"),
            token: Token::new(octocat(), "tok_1".to_owned(), "laptop", at(0).now_ms)?,
        })
        .await?;
    let first = store.task(&key()?, 1, None).await?;
    let second = store.task(&key()?, 2, None).await?;
    let changes = store.changes(&key()?, 0, 1000).await?;
    store.pool.close().await;

    // Act
    let reopened = SqliteStore::open(&path).await?;
    let semantic = SearchQuery {
        semantic: Some(Semantic {
            model: MODEL.to_owned(),
            vector: vec![0.0, 1.0],
        }),
        ..SearchQuery::new("zzz", Scope::All, Some(50))?
    };
    let searched = reopened.search(&key()?, &semantic).await?;
    let authenticated = reopened
        .authenticate(SecretHash::of("ags_1"), at(1).now_ms)
        .await?;
    let migrations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
        .fetch_one(&reopened.pool)
        .await
        .map_err(SqliteError::from)?;

    // Assert
    assert_eq!(reopened.task(&key()?, 1, None).await?, first);
    assert_eq!(reopened.task(&key()?, 2, None).await?, second);
    assert_eq!(reopened.changes(&key()?, 0, 1000).await?, changes);
    assert!(first.entry.hold.is_some());
    let found: Vec<(u64, bool)> = searched
        .found
        .iter()
        .map(|found| (found.entry.task.number, found.close))
        .collect();
    assert_eq!(found, [(2, true)]);
    assert_eq!(
        authenticated.map(|token| token.account.github_id),
        Some(octocat().github_id)
    );
    assert_eq!(migrations, 15);

    Ok(())
}

#[tokio::test]
async fn a_file_written_before_research_is_migrated_and_its_rows_read_as_before() -> TestResult {
    // Arrange: a file as the version before research tasks left it, with a
    // task, and a store that later made the research migration.
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    seed(&store).await?;
    create_tasks(&store, &["Kept"]).await?;
    let before = store.task(&key()?, 1, None).await?;
    for statement in [
        "ALTER TABLE task DROP COLUMN spike",
        "ALTER TABLE task DROP COLUMN spike_outcome",
        "DELETE FROM _sqlx_migrations WHERE version = 6",
    ] {
        sqlx::query(statement)
            .execute(&store.pool)
            .await
            .map_err(SqliteError::from)?;
    }
    store.pool.close().await;

    // Act
    let reopened = SqliteStore::open(&path).await?;
    let after = reopened.task(&key()?, 1, None).await?;
    let migrations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
        .fetch_one(&reopened.pool)
        .await
        .map_err(SqliteError::from)?;
    reopened
        .create_task(&key()?, research_test::new_research("Try it")?)
        .await?;
    let research = reopened.task(&key()?, 2, None).await?;
    let stored: String = sqlx::query_scalar("SELECT kind FROM task WHERE number = 2")
        .fetch_one(&reopened.pool)
        .await
        .map_err(SqliteError::from)?;

    // Assert
    assert_eq!(after, before);
    assert_eq!(migrations, 15);
    assert!(research.entry.task.research.is_some());
    assert_eq!(research.entry.task.kind, TaskKind::Research);
    assert_eq!(stored, r#""spike""#, "a file keeps the name it always had");

    Ok(())
}

#[tokio::test]
async fn the_review_schedule_migration_applies_to_a_file_that_holds_rows() -> TestResult {
    // Arrange: a populated file in the state before the migration, which has
    // no table of schedules and no record of the migration.
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    seed(&store).await?;
    create_tasks(&store, &["Login rate limit"]).await?;
    let before = store.task(&key()?, 1, None).await?;
    for statement in [
        "DROP TABLE review_schedule",
        "DELETE FROM _sqlx_migrations WHERE description = 'review schedule'",
    ] {
        sqlx::query(statement)
            .execute(&store.pool)
            .await
            .map_err(SqliteError::from)?;
    }
    store.pool.close().await;

    // Act
    let reopened = SqliteStore::open(&path).await?;
    let schedule = reopened
        .set_review_schedule(
            &key()?,
            &Schedule {
                enabled: true,
                every_days: 14,
                lens: Lens::Security,
                milestone: 1,
                next_due_at_ms: None,
                on_dependency_change: false,
                scope: String::new(),
                time_box_hours: 4,
            },
            &octocat(),
            5,
        )
        .await?;
    let kept = reopened.review_schedules(&key()?).await?;
    let after = reopened.task(&key()?, 1, None).await?;

    // Assert
    assert_eq!(kept, [schedule]);
    assert_eq!(after.entry, before.entry);

    Ok(())
}

#[tokio::test]
async fn the_review_task_migration_applies_to_a_file_that_holds_rows() -> TestResult {
    // Arrange: a populated file in the state before the migration, which has
    // no column for a review and no record of the migration.
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    seed(&store).await?;
    create_tasks(&store, &["Kept"]).await?;
    let before = store.task(&key()?, 1, None).await?;
    for statement in [
        "ALTER TABLE task DROP COLUMN review",
        "DELETE FROM _sqlx_migrations WHERE description = 'review task'",
    ] {
        sqlx::query(statement)
            .execute(&store.pool)
            .await
            .map_err(SqliteError::from)?;
    }
    store.pool.close().await;

    // Act
    let reopened = SqliteStore::open(&path).await?;
    let after = reopened.task(&key()?, 1, None).await?;
    let migrations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
        .fetch_one(&reopened.pool)
        .await
        .map_err(SqliteError::from)?;

    // Assert
    assert_eq!(after, before);
    assert_eq!(migrations, 15);
    assert_eq!(after.entry.task.review, None);

    Ok(())
}

#[tokio::test]
async fn the_review_record_migration_applies_to_a_file_that_holds_rows_and_records_survive_a_reopen()
-> TestResult {
    // Arrange: a populated file in the state before the migration, which has
    // no table for review records and no record of the migration.
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    seed(&store).await?;
    create_tasks(&store, &["Kept"]).await?;
    let before = store.task(&key()?, 1, None).await?;
    for statement in [
        "DROP TABLE review_record",
        "DELETE FROM _sqlx_migrations WHERE description = 'review record'",
    ] {
        sqlx::query(statement)
            .execute(&store.pool)
            .await
            .map_err(SqliteError::from)?;
    }
    store.pool.close().await;

    // Act
    let reopened = SqliteStore::open(&path).await?;
    let after = reopened.task(&key()?, 1, None).await?;
    let records = reopened.review_records(&key()?, Lens::Security, 5).await?;
    let migrations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
        .fetch_one(&reopened.pool)
        .await
        .map_err(SqliteError::from)?;

    // Assert
    assert_eq!(after, before);
    assert_eq!(records, Vec::new());
    assert_eq!(migrations, 15);

    Ok(())
}

#[tokio::test]
async fn a_file_written_before_block_waits_reads_its_blocks_as_outside_waits_and_its_claims_unmarked()
-> TestResult {
    // Arrange: a file as the version before block waits left it, whose task is
    // blocked and held.
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    hold_first_task(&store).await?;
    for statement in [
        "UPDATE task SET blocked = '{\"reason\":\"the vendor\",\"since_ms\":5}' WHERE number = 1",
        "ALTER TABLE claim DROP COLUMN held_until_ms",
        "DROP TABLE wait_notice",
        "DELETE FROM _sqlx_migrations WHERE description = 'block wait'",
    ] {
        sqlx::query(statement)
            .execute(&store.pool)
            .await
            .map_err(SqliteError::from)?;
    }
    store.pool.close().await;

    // Act
    let reopened = SqliteStore::open(&path).await?;
    let entry = reopened.task(&key()?, 1, None).await?.entry;
    let notices: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM wait_notice")
        .fetch_one(&reopened.pool)
        .await
        .map_err(SqliteError::from)?;

    // Assert
    assert_eq!(
        entry.task.blocked,
        Some(Blocked {
            check_at_ms: None,
            reason: "the vendor".to_owned(),
            since_ms: 5,
            waits_on: Wait::Outside,
        })
    );
    assert_eq!(entry.hold.map(|hold| hold.held_until_ms), Some(None));
    assert_eq!(notices, 0);

    Ok(())
}

#[tokio::test]
async fn the_stale_claim_notice_migration_applies_to_a_file_that_holds_rows_and_notices_survive_a_reopen()
-> TestResult {
    // Arrange: a populated file in the state before the migration, which has
    // no table for stale-claim notices and no record of the migration.
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    seed(&store).await?;
    create_tasks(&store, &["Kept"]).await?;
    let before = store.task(&key()?, 1, None).await?;
    for statement in [
        "DROP TABLE stale_claim_notice",
        "DELETE FROM _sqlx_migrations WHERE description = 'stale claim notice'",
    ] {
        sqlx::query(statement)
            .execute(&store.pool)
            .await
            .map_err(SqliteError::from)?;
    }
    store.pool.close().await;
    let reopened = SqliteStore::open(&path).await?;
    let first = StaleKey {
        task: 1,
        quiet_since_ms: 40,
        reminder: false,
    };
    let reminder = StaleKey {
        reminder: true,
        ..first
    };
    reopened
        .insert_stale_notice(&key()?, first, 700, 100)
        .await?;
    reopened
        .insert_stale_notice(&key()?, reminder, 900, 100)
        .await?;
    reopened
        .change_stale_notices(
            &[(key()?.project, first)],
            NoticeChange::End(NoticeEnding::Answered(NoticeOutcome::OptedOut)),
            800,
        )
        .await?;
    reopened.pool.close().await;

    // Act
    let again = SqliteStore::open(&path).await?;
    let after = again.task(&key()?, 1, None).await?;
    let migrations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
        .fetch_one(&again.pool)
        .await
        .map_err(SqliteError::from)?;
    let ended = again.stale_notice(&key()?.project, first).await?;
    let waiting = again.stale_notice(&key()?.project, reminder).await?;

    // Assert
    assert_eq!(after, before);
    assert_eq!(migrations, 15);
    assert_eq!(
        ended.map(|notice| (notice.status, notice.outcome, notice.attempts)),
        Some((NoticeStatus::Skipped, Some(NoticeOutcome::OptedOut), 1))
    );
    assert_eq!(waiting, Some(Notice::new(reminder, 900, 100)));

    Ok(())
}

#[tokio::test]
async fn the_usage_migration_applies_to_a_file_that_holds_rows_and_reports_survive_a_reopen()
-> TestResult {
    // Arrange: a populated file in the state before the migration, which has
    // no table for usage and no record of the migration.
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    seed(&store).await?;
    create_tasks(&store, &["Kept"]).await?;
    let before = store.task(&key()?, 1, None).await?;
    for statement in [
        "DROP TABLE task_usage",
        "DELETE FROM _sqlx_migrations WHERE description = 'task usage'",
    ] {
        sqlx::query(statement)
            .execute(&store.pool)
            .await
            .map_err(SqliteError::from)?;
    }
    store.pool.close().await;
    let reopened = SqliteStore::open(&path).await?;
    for report in [usage_test::full("run-1"), usage_test::tokens("run-2", 0)] {
        reopened
            .report_usage(&key()?, 1, report, &octocat(), TEST_NOW_MS)
            .await?;
    }
    let stored = reopened.task_usage(&key()?, 1).await?;
    reopened.pool.close().await;

    // Act
    let again = SqliteStore::open(&path).await?;
    let after = again.task(&key()?, 1, None).await?;
    let read = again.task_usage(&key()?, 1).await?;

    // Assert
    assert_eq!(after, before);
    let reports: Vec<_> = read.iter().map(|usage| usage.report.clone()).collect();
    assert_eq!(
        reports,
        [usage_test::full("run-1"), usage_test::tokens("run-2", 0)]
    );
    assert_eq!(read, stored);

    Ok(())
}

#[tokio::test]
async fn the_records_of_finished_reviews_outlive_the_store_in_the_order_they_were_made()
-> TestResult {
    // Arrange: two finished reviews of one lens, and a board record.
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    seed_review(&store, Lens::Docs, 1_000).await?;
    hold(&store, 1).await?;
    finish_review(&store, 1, Report::default(), 2_000).await?;
    let before = store.review_records(&key()?, Lens::Docs, 5).await?;
    let standing = store.review_standing(&key()?).await?;
    store.pool.close().await;

    // Act
    let reopened = SqliteStore::open(&path).await?;
    let after = reopened.review_records(&key()?, Lens::Docs, 5).await?;
    let again = reopened.review_standing(&key()?).await?;

    // Assert
    assert_eq!(before.len(), 1);
    assert_eq!(after, before);
    assert_eq!(again, standing);

    Ok(())
}

#[tokio::test]
async fn a_file_written_before_creators_is_migrated_and_each_project_starts_with_its_owner()
-> TestResult {
    // Arrange: a file as the version before creators left it, whose project
    // was created by one account and is owned by another since.
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    seed(&store).await?;
    invitation_test::admit(&store, &[STRANGER], 1).await?;
    store.transfer_ownership(&key()?, STRANGER).await?;
    for statement in [
        "DROP INDEX project_by_creator",
        "ALTER TABLE project DROP COLUMN created_by",
        "DELETE FROM _sqlx_migrations WHERE version = 10",
    ] {
        sqlx::query(statement)
            .execute(&store.pool)
            .await
            .map_err(SqliteError::from)?;
    }
    store.pool.close().await;

    // Act
    let reopened = SqliteStore::open(&path).await?;
    let project = reopened
        .find_project(STRANGER, &ProjectKey::parse(PROJECT_KEY)?)
        .await?;
    let migrations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
        .fetch_one(&reopened.pool)
        .await
        .map_err(SqliteError::from)?;

    // Assert
    assert_eq!(
        project.map(|project| (project.id.owner, project.created_by)),
        Some((STRANGER, STRANGER))
    );
    assert_eq!(migrations, 15);

    Ok(())
}

#[tokio::test]
async fn the_roster_and_the_identifiers_it_issued_outlive_the_store_over_a_file() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    let alice = store.add_roster_member("alice", 10).await?;
    let bob = store.add_roster_member("bob", 20).await?;
    store.remove_roster_member(bob.id).await?;
    store.pool.close().await;

    // Act
    let reopened = SqliteStore::open(&path).await?;
    let roster = reopened.roster().await?;
    let carol = reopened.add_roster_member("carol", 30).await?;

    // Assert
    assert_eq!(roster, vec![alice]);
    assert!(carol.id > bob.id);

    Ok(())
}

#[tokio::test]
async fn the_workers_of_an_account_outlive_the_store_over_a_file() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    let report = WorkerReport {
        cores: 4_096,
        disk_floor_gb: Some(u64::MAX),
        disk_free_gb: u64::MAX,
        disk_total_gb: u64::MAX,
        load_1m: 0.1,
        load_5m: 100_000.0,
        load_15m: 1.0 / 3.0,
        max_slots: 32,
        memory_pressure: MemoryPressure::Critical,
        name: "Studio".to_owned(),
        pool: "home".to_owned(),
        repositories: vec!["octo/widgets".to_owned()],
    };
    let stored = store
        .report_worker(octocat().github_id, report, 1_000)
        .await?;
    store.pool.close().await;

    // Act
    let reopened = SqliteStore::open(&path).await?;
    let listed = reopened.workers(octocat().github_id).await?;

    // Assert
    assert_eq!(listed, vec![stored]);

    Ok(())
}

#[tokio::test]
async fn simultaneous_writes_of_stores_over_one_file_take_turns() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let stores = [
        SqliteStore::open(&path).await?,
        SqliteStore::open(&path).await?,
    ];
    seed(&stores[0]).await?;

    // Act
    let stores = &stores;
    let created = join_all((0..16).map(|index| async move {
        let store = &stores[index % 2];

        store
            .create_task(&key()?, new_task(&format!("Task {index}"))?)
            .await
    }))
    .await;

    // Assert
    let mut numbers = Vec::new();
    for entry in created {
        numbers.push(entry?.value.task.number);
    }
    numbers.sort_unstable();
    assert_eq!(numbers, (1..=16).collect::<Vec<u64>>());
    let seqs: Vec<u64> = stores[1]
        .changes(&key()?, 0, 1000)
        .await?
        .events
        .iter()
        .map(|event| event.seq)
        .collect();
    assert_eq!(seqs, (1..=17).collect::<Vec<u64>>());

    Ok(())
}

#[tokio::test]
async fn a_store_in_memory_keeps_what_it_is_given_while_it_lives() -> TestResult {
    // Arrange
    let store = SqliteStore::open(Path::new(":memory:")).await?;
    seed(&store).await?;

    // Act
    create_tasks(&store, &["One"]).await?;

    // Assert
    assert_eq!(store.task(&key()?, 1, None).await?.entry.task.title, "One");

    Ok(())
}

#[tokio::test]
async fn a_closed_database_fails_reads_and_writes_as_internal_failures() -> TestResult {
    // Arrange
    let fixture = Fixture::open().await?;
    seed(&fixture.store).await?;
    fixture.store.pool.close().await;

    // Act
    let read = fixture.store.member_projects(1).await;
    let write = fixture.store.create_task(&key()?, new_task("One")?).await;

    // Assert
    assert!(failure(read)?.starts_with("SQLite operation failed"));
    assert!(failure(write)?.starts_with("SQLite operation failed"));

    Ok(())
}

#[tokio::test]
async fn a_file_that_cannot_be_created_is_not_opened() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let blocker = directory.path().join("file");
    std::fs::write(&blocker, b"").map_err(|error| SyncError::Internal(Box::new(error)))?;

    // Act
    let opened = SqliteStore::open(&blocker.join("sync.db")).await;

    // Assert
    let error = opened.err().map(|error| error.to_string());
    assert!(
        error.is_some_and(|text| text.starts_with("the SQLite file could not be opened")),
        "a path below a file is not a database"
    );

    Ok(())
}

#[tokio::test]
async fn a_stored_row_the_store_did_not_write_fails_the_operation_that_reads_it() -> TestResult {
    // Arrange
    let fixture = Fixture::open().await?;
    seed(&fixture.store).await?;
    create_tasks(&fixture.store, &["One"]).await?;
    sqlx::query("UPDATE task SET status = 'weird'")
        .execute(&fixture.store.pool)
        .await
        .map_err(SqliteError::from)?;

    // Act
    let malformed = fixture.store.task(&key()?, 1, None).await;
    sqlx::query("UPDATE task SET status = 'open', kind = 'not json'")
        .execute(&fixture.store.pool)
        .await
        .map_err(SqliteError::from)?;
    let invalid = fixture.store.task(&key()?, 1, None).await;

    // Assert
    assert_eq!(failure(malformed)?, "a stored row is malformed");
    assert!(failure(invalid)?.starts_with("a stored value is not valid JSON"));

    Ok(())
}
