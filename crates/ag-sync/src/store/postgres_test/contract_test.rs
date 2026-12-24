//! The store contract against Postgres, each scenario in a fresh database.

use super::database_test::TestDatabase;
use crate::domain::notice::{ClosureKey, Notice, NoticeKey, StaleKey, WaitKey};
use crate::domain::project::ProjectId;
use crate::domain::refusal::SyncError;
use crate::store::contract::support_test::{Joinable, Noticed, TestResult};
use crate::store::contract::{
    acceptance_test, agent_decision_test, block_test, call_test, change_decision_test,
    checkpoint_test, claim_release_test, claim_test, claim_worker_test, closing_check_test,
    closure_test, concurrency_test, decision_answer_test, decision_test, dependency_test,
    digest_test, earlier_decision_test, edit_test, embedding_test, empty_milestone_test,
    follow_up_test, funnel_test, human_input_test, idea_decision_test, idea_planning_test,
    idea_test, invitation_test, joinable_scenarios, kind_test, leave_test, link_test, member_test,
    milestone_dependency_test, milestone_test, milestone_usage_test, notice_test,
    noticed_scenarios, other_claims_test, ownership_test, person_only_test, person_wait_test,
    project_test, pull_request_test, quota_test, recorded_decision_test, released_test,
    repair_test, repository_test, review_due_test, review_record_test, review_schedule_test,
    roadmap_test, roster_test, rule_test, scenarios, settle_test, spike_test, stale_notice_test,
    status_test, task_test, task_time_test, token_test, undelivered_test, unfinished_test,
    usage_test, wait_test, work_test, work_time_test, worker_test,
};
use crate::store::postgres::{PostgresStore, record};

/// Runs each scenario against the store connected to a fresh database,
/// which the store migrates itself, as it does at startup.
macro_rules! in_postgres {
    ($($module:ident::$scenario:ident),* $(,)?) => {$(
        #[tokio::test]
        async fn $scenario() -> TestResult {
            let database = TestDatabase::create().await;
            let outcome: TestResult = async {
                let store = PostgresStore::connect_with(database.options()).await?;
                let outcome = $module::$scenario(&store).await;
                store.close().await;

                outcome
            }
            .await;
            database.remove().await;

            outcome
        }
    )*};
}

scenarios!(in_postgres);

#[async_trait::async_trait]
impl Joinable for PostgresStore {
    async fn join(&self, project: &ProjectId, member: u64) -> TestResult {
        sqlx::query(
            "INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms) \
             SELECT id, $3, 'member', owner_github_id, created_at_ms FROM projects WHERE \
             owner_github_id = $1 AND key = $2",
        )
        .bind(i64::try_from(project.owner).map_err(|error| SyncError::Internal(error.into()))?)
        .bind(project.key.as_str())
        .bind(i64::try_from(member).map_err(|error| SyncError::Internal(error.into()))?)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn leave(&self, project: &ProjectId, member: u64) -> TestResult {
        sqlx::query(
            "DELETE FROM project_members m USING projects p WHERE m.project_id = p.id AND \
             p.owner_github_id = $1 AND p.key = $2 AND m.github_id = $3",
        )
        .bind(i64::try_from(project.owner).map_err(|error| SyncError::Internal(error.into()))?)
        .bind(project.key.as_str())
        .bind(i64::try_from(member).map_err(|error| SyncError::Internal(error.into()))?)
        .execute(&self.pool)
        .await?;

        Ok(())
    }
}

joinable_scenarios!(in_postgres);

#[async_trait::async_trait]
impl Noticed for PostgresStore {
    async fn notice(&self, project: &ProjectId, key: NoticeKey) -> TestResult<Option<Notice>> {
        let row = sqlx::query(concat!(
            "SELECT ",
            record::notice_columns!(),
            " FROM question_notices n JOIN projects p ON p.id = n.project_id WHERE \
             p.owner_github_id = $1 AND p.key = $2 AND n.task_number = $3 AND n.set_at_ms = $4"
        ))
        .bind(record::bound(project.owner))
        .bind(project.key.as_str())
        .bind(record::bound(key.task))
        .bind(record::bound(key.set_at_ms))
        .fetch_optional(&self.pool)
        .await?;

        row.as_ref().map(record::notice_of).transpose()
    }

    async fn closure(
        &self,
        project: &ProjectId,
        key: ClosureKey,
    ) -> TestResult<Option<Notice<ClosureKey>>> {
        let row = sqlx::query(concat!(
            "SELECT ",
            record::closure_columns!(),
            " FROM closure_notices n JOIN projects p ON p.id = n.project_id WHERE \
             p.owner_github_id = $1 AND p.key = $2 AND n.milestone_number = $3 AND n.closed_at_ms \
             = $4"
        ))
        .bind(record::bound(project.owner))
        .bind(project.key.as_str())
        .bind(record::bound(key.milestone))
        .bind(record::bound(key.closed_at_ms))
        .fetch_optional(&self.pool)
        .await?;

        row.as_ref().map(record::closure_of).transpose()
    }

    async fn stale_notice(
        &self,
        project: &ProjectId,
        key: StaleKey,
    ) -> TestResult<Option<Notice<StaleKey>>> {
        let row = sqlx::query(concat!(
            "SELECT ",
            record::stale_columns!(),
            " FROM stale_claim_notices n JOIN projects p ON p.id = n.project_id WHERE \
             p.owner_github_id = $1 AND p.key = $2 AND n.task_number = $3 AND n.quiet_since_ms = \
             $4 AND n.reminder = $5"
        ))
        .bind(record::bound(project.owner))
        .bind(project.key.as_str())
        .bind(record::bound(key.task))
        .bind(record::bound(key.quiet_since_ms))
        .bind(key.reminder)
        .fetch_optional(&self.pool)
        .await?;

        row.as_ref().map(record::stale_of).transpose()
    }

    async fn wait_notice(
        &self,
        project: &ProjectId,
        key: WaitKey,
    ) -> TestResult<Option<Notice<WaitKey>>> {
        let row = sqlx::query(concat!(
            "SELECT ",
            record::wait_notice_columns!(),
            " FROM wait_notices n JOIN projects p ON p.id = n.project_id WHERE p.owner_github_id \
             = $1 AND p.key = $2 AND n.task_number = $3 AND n.check_at_ms = $4 AND \
             n.recipient_github_id = $5"
        ))
        .bind(record::bound(project.owner))
        .bind(project.key.as_str())
        .bind(record::bound(key.task))
        .bind(record::bound(key.check_at_ms))
        .bind(record::bound(key.recipient_github_id))
        .fetch_optional(&self.pool)
        .await?;

        row.as_ref().map(record::wait_notice_of).transpose()
    }
}

noticed_scenarios!(in_postgres);
