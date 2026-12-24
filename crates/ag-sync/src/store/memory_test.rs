//! The store contract against the in-memory store.

use ag_sync_types::model::MemberRole;

use crate::domain::member::Member;
use crate::domain::notice::{ClosureKey, Notice, NoticeKey, StaleKey, WaitKey};
use crate::domain::project::ProjectId;
use crate::domain::refusal::Refusal;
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
use crate::store::memory::MemoryStore;

/// Runs each scenario against a fresh in-memory store.
macro_rules! in_memory {
    ($($module:ident::$scenario:ident),* $(,)?) => {$(
        #[tokio::test]
        async fn $scenario() -> TestResult {
            $module::$scenario(&MemoryStore::default()).await
        }
    )*};
}

scenarios!(in_memory);

#[async_trait::async_trait]
impl Joinable for MemoryStore {
    async fn join(&self, project: &ProjectId, member: u64) -> TestResult {
        self.state()
            .projects
            .get_mut(project)
            .ok_or(Refusal::ProjectNotFound)?
            .members
            .insert(
                member,
                Member {
                    added_at_ms: 0,
                    added_by: project.owner,
                    github_id: member,
                    role: MemberRole::Member,
                },
            );

        Ok(())
    }

    async fn leave(&self, project: &ProjectId, member: u64) -> TestResult {
        self.state()
            .projects
            .get_mut(project)
            .ok_or(Refusal::ProjectNotFound)?
            .members
            .remove(&member);

        Ok(())
    }
}

joinable_scenarios!(in_memory);

#[async_trait::async_trait]
impl Noticed for MemoryStore {
    async fn notice(&self, project: &ProjectId, key: NoticeKey) -> TestResult<Option<Notice>> {
        Ok(self
            .state()
            .projects
            .get(project)
            .ok_or(Refusal::ProjectNotFound)?
            .notices
            .get(&key)
            .copied())
    }

    async fn closure(
        &self,
        project: &ProjectId,
        key: ClosureKey,
    ) -> TestResult<Option<Notice<ClosureKey>>> {
        Ok(self
            .state()
            .projects
            .get(project)
            .ok_or(Refusal::ProjectNotFound)?
            .closures
            .get(&key)
            .copied())
    }

    async fn stale_notice(
        &self,
        project: &ProjectId,
        key: StaleKey,
    ) -> TestResult<Option<Notice<StaleKey>>> {
        Ok(self
            .state()
            .projects
            .get(project)
            .ok_or(Refusal::ProjectNotFound)?
            .stale_notices
            .get(&key)
            .copied())
    }

    async fn wait_notice(
        &self,
        project: &ProjectId,
        key: WaitKey,
    ) -> TestResult<Option<Notice<WaitKey>>> {
        Ok(self
            .state()
            .projects
            .get(project)
            .ok_or(Refusal::ProjectNotFound)?
            .wait_notices
            .get(&key)
            .copied())
    }
}

noticed_scenarios!(in_memory);
