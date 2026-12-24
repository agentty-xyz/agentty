//! Store doubles for the tests of this crate and, behind the `test-utils`
//! feature, of a program that embeds it.

use std::collections::BTreeMap;
use std::sync::Arc;

use ag_sync_types::block::Request as BlockRequest;
use ag_sync_types::decision_change::PersonAnswer;
use ag_sync_types::decision_record::{AgentDecision, DecisionRecord, RuleDraft};
use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::funnel::OnboardingFunnel;
use ag_sync_types::human_input::Topic;
use ag_sync_types::idea::Idea;
use ag_sync_types::model::{DoneWork, MilestoneStatus, RoadmapScope, StandingDecision};
use ag_sync_types::proposal::{Proposal, Snapshot};
use ag_sync_types::review::{Lens, ReviewRecord, ReviewSchedule, Schedule};
use ag_sync_types::roadmap::{RoadmapLimits, RoadmapRead};
use ag_sync_types::usage::{MilestoneUsage, SourceUsage, UsageReport};
use ag_sync_types::worker::WorkerReport;
use async_trait::async_trait;

use super::{
    Acceptance, Accepted, AnswerRecorded, Changes, Claimed, ClosedTask, Costed, Edited,
    FinishedSpike, Listed, MilestoneLimits, MilestoneView, NewMilestone, NewTask, Noted, Overview,
    PlannedTask, Recovered, Releaser, ReviewFound, Searched, Seed, Started, Status, StatusLimits,
    Store, TakenIdea, TaskView,
};
use crate::domain::account::Account;
use crate::domain::automatic_release::ReleasedTask;
use crate::domain::block_wait::KnownLogin;
use crate::domain::claim::{ClaimRequest, NextRelease, Note, OtherClaims, ReleaseStep};
use crate::domain::decision_record::{
    DecisionQuery, DigestDecisions, DigestQuery, RecentDecisions, RecentQuery,
};
use crate::domain::dependency::DependencyChange;
use crate::domain::earlier_decision::{Compared, EarlierQuery};
use crate::domain::empty_milestone::{EmptyMilestone, NextCheck};
use crate::domain::funnel::Window;
use crate::domain::idea::IdeaId;
use crate::domain::link::LinkChange;
use crate::domain::member::{Departure, Invitation, InvitationId, Members, Received};
use crate::domain::milestone::{Milestone, MilestoneEdit};
use crate::domain::notice::{
    ClosureKey, DigestKey, DueNotice, Notice, NoticeChange, NoticeEnding, NoticeKey, ProjectHead,
    StaleKey, WaitKey,
};
use crate::domain::project::{Project, ProjectAccess, ProjectKey};
use crate::domain::pull_request::{Applied, ClosedPullRequest, LinkedTask};
use crate::domain::refusal::SyncError;
use crate::domain::related::{Embedded, Finished};
use crate::domain::repair::Followed;
use crate::domain::review::{Due, Outcome, Request, Requested, Requester, Standing};
use crate::domain::roster::RosterMember;
use crate::domain::search::SearchQuery;
use crate::domain::secret::SecretHash;
use crate::domain::task::{Cancellation, Finish, KindChange, Staleness, TaskEntry};
use crate::domain::token::{AuthenticatedToken, NewToken, Token};
use crate::domain::usage::UsageChange;
use crate::domain::wait::{AccountWaits, NextWait, SentWait};
use crate::domain::work::Work;
use crate::domain::worker::{Reported, WorkerClaim};
use crate::embedding::{Pending, PendingDecision, Position};

/// A store that fails every operation, except that it may authenticate
/// every token as one account, so a suite can reach the failure after
/// authentication, or do an agent's work in another store, so a suite can
/// reach the failures after a claim or a decision committed.
///
/// Available with the `test-utils` feature, which a program enables in its
/// development dependencies. It implements every method of [`Store`], so a
/// program needs no double of its own that follows the port.
#[derive(Default)]
pub struct FailingStore {
    authenticates: Option<Account>,
    works_in: Option<Arc<dyn Store>>,
}

impl FailingStore {
    /// Returns a store that authenticates every token as `account` and
    /// fails everything else.
    pub fn authenticating(account: Account) -> Self {
        Self {
            authenticates: Some(account),
            works_in: None,
        }
    }

    /// Returns a store that claims a task, records an agent's decision, and
    /// reads a task and the milestones in `store`, and fails everything else.
    pub fn working_in(store: Arc<dyn Store>) -> Self {
        Self {
            authenticates: None,
            works_in: Some(store),
        }
    }

    /// Returns the store an agent's work is done in.
    fn work(&self) -> Result<&dyn Store, SyncError> {
        self.works_in.as_deref().ok_or_else(unavailable)
    }
}

/// The failure every operation of [`FailingStore`] answers.
fn unavailable() -> SyncError {
    SyncError::Internal("store is unavailable".into())
}

// A provided method of the port must fail here too, not run its default.
#[deny(clippy::missing_trait_methods)]
#[async_trait]
impl Store for FailingStore {
    async fn create_project(&self, _project: Project, _seed: Seed) -> Result<Project, SyncError> {
        Err(unavailable())
    }

    async fn create_project_in_quota(
        &self,
        _project: Project,
        _seed: Seed,
    ) -> Result<Project, SyncError> {
        Err(unavailable())
    }

    async fn list_projects(
        &self,
        _owner: u64,
        _staleness: Staleness,
    ) -> Result<Vec<Listed>, SyncError> {
        Err(unavailable())
    }

    async fn member_projects(&self, _member: u64) -> Result<Vec<Project>, SyncError> {
        Err(unavailable())
    }

    async fn find_project(
        &self,
        _member: u64,
        _key: &ProjectKey,
    ) -> Result<Option<Project>, SyncError> {
        Err(unavailable())
    }

    async fn overview(
        &self,
        _project: &ProjectAccess,
        _closed_limit: usize,
        _event_limit: usize,
        _staleness: Staleness,
    ) -> Result<Overview, SyncError> {
        Err(unavailable())
    }

    async fn review_found(
        &self,
        _project: &ProjectAccess,
        _model: Option<&str>,
    ) -> Result<ReviewFound, SyncError> {
        Err(unavailable())
    }

    async fn recent_spike_outcomes(
        &self,
        _project: &ProjectAccess,
        _limit: usize,
    ) -> Result<Vec<FinishedSpike>, SyncError> {
        Err(unavailable())
    }

    async fn status(
        &self,
        _project: &ProjectAccess,
        _limits: StatusLimits,
        _staleness: Staleness,
    ) -> Result<Status, SyncError> {
        Err(unavailable())
    }

    async fn roadmap(
        &self,
        _project: &ProjectAccess,
        _scope: RoadmapScope,
        _done: Option<DoneWork>,
        _limits: RoadmapLimits,
        _staleness: Staleness,
    ) -> Result<RoadmapRead, SyncError> {
        Err(unavailable())
    }

    async fn task(
        &self,
        project: &ProjectAccess,
        number: u64,
        event_limit: Option<usize>,
    ) -> Result<TaskView, SyncError> {
        self.work()?.task(project, number, event_limit).await
    }

    async fn search(
        &self,
        _project: &ProjectAccess,
        _query: &SearchQuery,
    ) -> Result<Searched, SyncError> {
        Err(unavailable())
    }

    async fn open_embeddings(
        &self,
        _project: &ProjectAccess,
        _model: &str,
    ) -> Result<Vec<Embedded>, SyncError> {
        Err(unavailable())
    }

    async fn finished_spikes(
        &self,
        _project: &ProjectAccess,
        _model: Option<&str>,
    ) -> Result<Vec<Finished>, SyncError> {
        Err(unavailable())
    }

    async fn pending_embeddings(
        &self,
        _model: &str,
        _after: Option<&Position>,
        _limit: usize,
    ) -> Result<Vec<Pending>, SyncError> {
        Err(unavailable())
    }

    async fn store_embedding(
        &self,
        _pending: &Pending,
        _model: &str,
        _vector: &[f32],
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn changes(
        &self,
        _project: &ProjectAccess,
        _after: u64,
        _limit: usize,
    ) -> Result<Changes, SyncError> {
        Err(unavailable())
    }

    async fn create_task(
        &self,
        _project: &ProjectAccess,
        _task: NewTask,
    ) -> Result<Costed<TaskEntry>, SyncError> {
        Err(unavailable())
    }

    async fn create_tasks(
        &self,
        _project: &ProjectAccess,
        _tasks: Vec<PlannedTask>,
    ) -> Result<Costed<Vec<TaskEntry>>, SyncError> {
        Err(unavailable())
    }

    async fn set_task_milestone(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _milestone: u64,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        Err(unavailable())
    }

    async fn change_task_dependencies(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _change: DependencyChange,
        _actor: &Account,
        _session: Option<String>,
        _at_ms: u64,
    ) -> Result<Costed<TaskEntry>, SyncError> {
        Err(unavailable())
    }

    async fn edit_task(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _request: EditRequest,
        _actor: &Account,
        _session: Option<String>,
        _at_ms: u64,
    ) -> Result<Edited, SyncError> {
        Err(unavailable())
    }

    async fn change_task_kind(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _change: KindChange,
        _actor: &Account,
        _session: Option<String>,
        _at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        Err(unavailable())
    }

    async fn set_task_repository(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _requested: &str,
        _actor: &Account,
        _session: Option<String>,
        _at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        Err(unavailable())
    }

    async fn change_repositories(
        &self,
        _project: &ProjectAccess,
        _change: (&[String], &[String]),
        _actor: &Account,
        _session: Option<String>,
        _at_ms: u64,
    ) -> Result<Project, SyncError> {
        Err(unavailable())
    }

    async fn decisions(
        &self,
        _project: &ProjectAccess,
    ) -> Result<Vec<StandingDecision>, SyncError> {
        Err(unavailable())
    }

    async fn set_decision(
        &self,
        _project: &ProjectAccess,
        _decision: (Topic, &str),
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<StandingDecision, SyncError> {
        Err(unavailable())
    }

    async fn revoke_decision(
        &self,
        _project: &ProjectAccess,
        _topic: Topic,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<(), SyncError> {
        Err(unavailable())
    }

    async fn set_agents_decide(
        &self,
        _project: &ProjectAccess,
        _on: bool,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<Project, SyncError> {
        Err(unavailable())
    }

    async fn record_agent_decision(
        &self,
        project: &ProjectAccess,
        number: u64,
        proof: SecretHash,
        decision: AgentDecision,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        self.work()?
            .record_agent_decision(project, number, proof, decision, actor, at_ms)
            .await
    }

    async fn decision_records(
        &self,
        _project: &ProjectAccess,
        _query: DecisionQuery,
    ) -> Result<Vec<DecisionRecord>, SyncError> {
        Err(unavailable())
    }

    async fn recent_agent_decisions(
        &self,
        _project: &ProjectAccess,
        _query: RecentQuery<'_>,
    ) -> Result<RecentDecisions, SyncError> {
        Err(unavailable())
    }

    async fn digest_decisions(
        &self,
        _project: &ProjectAccess,
        _query: DigestQuery,
    ) -> Result<DigestDecisions, SyncError> {
        Err(unavailable())
    }

    async fn set_rule(
        &self,
        _project: &ProjectAccess,
        _draft: RuleDraft,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        Err(unavailable())
    }

    async fn revoke_rule(
        &self,
        _project: &ProjectAccess,
        _seq: u64,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        Err(unavailable())
    }

    async fn pending_decision_embeddings(
        &self,
        _model: &str,
        _after: Option<&Position>,
        _limit: usize,
    ) -> Result<Vec<PendingDecision>, SyncError> {
        Err(unavailable())
    }

    async fn store_decision_embedding(
        &self,
        _pending: &PendingDecision,
        _model: &str,
        _vector: &[f32],
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn earlier_decisions(
        &self,
        _project: &ProjectAccess,
        _query: EarlierQuery<'_>,
    ) -> Result<Vec<Compared>, SyncError> {
        Err(unavailable())
    }

    async fn review_schedules(
        &self,
        _project: &ProjectAccess,
    ) -> Result<Vec<ReviewSchedule>, SyncError> {
        Err(unavailable())
    }

    async fn set_review_schedule(
        &self,
        _project: &ProjectAccess,
        _schedule: &Schedule,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<ReviewSchedule, SyncError> {
        Err(unavailable())
    }

    async fn remove_review_schedule(
        &self,
        _project: &ProjectAccess,
        _lens: Lens,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<(), SyncError> {
        Err(unavailable())
    }

    async fn apply_review_preset(
        &self,
        _project: &ProjectAccess,
        _milestone: u64,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<Vec<ReviewSchedule>, SyncError> {
        Err(unavailable())
    }

    async fn review_records(
        &self,
        _project: &ProjectAccess,
        _lens: Lens,
        _limit: usize,
    ) -> Result<Vec<ReviewRecord>, SyncError> {
        Err(unavailable())
    }

    async fn review_standing(&self, _project: &ProjectAccess) -> Result<Vec<Standing>, SyncError> {
        Err(unavailable())
    }

    async fn due_reviews(&self, _now_ms: u64, _limit: usize) -> Result<Vec<Due>, SyncError> {
        Err(unavailable())
    }

    async fn file_due_review(
        &self,
        _project: &ProjectAccess,
        _lens: Lens,
        _request: &Request,
        _now_ms: u64,
    ) -> Result<Outcome, SyncError> {
        Err(unavailable())
    }

    async fn lens_review(
        &self,
        _project: &ProjectAccess,
        _lens: Lens,
    ) -> Result<Option<Due>, SyncError> {
        Err(unavailable())
    }

    async fn file_requested_review(
        &self,
        _project: &ProjectAccess,
        _lens: Lens,
        _requester: &Requester,
        _request: &Request,
        _now_ms: u64,
    ) -> Result<Requested, SyncError> {
        Err(unavailable())
    }

    async fn submit_idea(
        &self,
        _project: &ProjectAccess,
        _id: &IdeaId,
        _text: &str,
        _submitter: &Account,
        _at_ms: u64,
    ) -> Result<Idea, SyncError> {
        Err(unavailable())
    }

    async fn take_idea(&self, _at_ms: u64) -> Result<Option<TakenIdea>, SyncError> {
        Err(unavailable())
    }

    async fn recover_ideas(&self, _now_ms: u64, _lease_ms: u64) -> Result<Recovered, SyncError> {
        Err(unavailable())
    }

    async fn propose_idea(
        &self,
        _project: &ProjectAccess,
        _id: &IdeaId,
        _run_ms: u64,
        _proposal: &Proposal,
        _at_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn accept_idea(
        &self,
        _project: &ProjectAccess,
        _id: &IdeaId,
        _acceptance: Acceptance,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<Accepted, SyncError> {
        Err(unavailable())
    }

    async fn reject_idea(
        &self,
        _project: &ProjectAccess,
        _id: &IdeaId,
        _reason: &str,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<Idea, SyncError> {
        Err(unavailable())
    }

    async fn fail_idea(
        &self,
        _project: &ProjectAccess,
        _id: &IdeaId,
        _run_ms: u64,
        _reason: &str,
        _at_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn proposal_snapshot(&self, _project: &ProjectAccess) -> Result<Snapshot, SyncError> {
        Err(unavailable())
    }

    async fn idea(&self, _project: &ProjectAccess, _id: &IdeaId) -> Result<Idea, SyncError> {
        Err(unavailable())
    }

    async fn ideas(&self, _project: &ProjectAccess, _limit: usize) -> Result<Vec<Idea>, SyncError> {
        Err(unavailable())
    }

    async fn set_task_blocked(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _request: BlockRequest,
        _actor: &Account,
        _session: Option<String>,
        _at_ms: u64,
    ) -> Result<(TaskEntry, bool), SyncError> {
        Err(unavailable())
    }

    async fn record_human_input(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _answer: &PersonAnswer,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<AnswerRecorded, SyncError> {
        Err(unavailable())
    }

    async fn change_task_links(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _change: LinkChange,
        _actor: &Account,
        _session: Option<String>,
        _at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        Err(unavailable())
    }

    async fn milestones(&self, project: &ProjectAccess) -> Result<Vec<Milestone>, SyncError> {
        self.work()?.milestones(project).await
    }

    async fn milestone(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _limits: MilestoneLimits,
        _staleness: Staleness,
    ) -> Result<MilestoneView, SyncError> {
        Err(unavailable())
    }

    async fn create_milestone(
        &self,
        _project: &ProjectAccess,
        _milestone: NewMilestone,
    ) -> Result<Milestone, SyncError> {
        Err(unavailable())
    }

    async fn edit_milestone(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _edit: MilestoneEdit,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        Err(unavailable())
    }

    async fn move_milestone(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _placement: ag_sync_types::milestone::Placement,
        _actor: &Account,
        _session: Option<String>,
        _at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        Err(unavailable())
    }

    async fn change_milestone_dependencies(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _change: DependencyChange,
        _actor: &Account,
        _session: Option<String>,
        _at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        Err(unavailable())
    }

    async fn close_milestone(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _closure: (MilestoneStatus, Option<&[u64]>),
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        Err(unavailable())
    }

    async fn reopen_milestone(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        Err(unavailable())
    }

    async fn claim_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: ClaimRequest,
    ) -> Result<Claimed, SyncError> {
        self.work()?.claim_task(project, number, request).await
    }

    async fn add_note(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _proof: SecretHash,
        _actor: &Account,
        _note: Note,
        _at_ms: u64,
    ) -> Result<Noted, SyncError> {
        Err(unavailable())
    }

    async fn finish_task(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _proof: SecretHash,
        _actor: &Account,
        _finish: Finish,
        _at_ms: u64,
    ) -> Result<ClosedTask, SyncError> {
        Err(unavailable())
    }

    async fn linked_tasks(
        &self,
        _pull_request: &ClosedPullRequest,
        _owners: &[u64],
    ) -> Result<Vec<LinkedTask>, SyncError> {
        Err(unavailable())
    }

    async fn apply_pull_request(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _pull_request: &ClosedPullRequest,
        _at_ms: u64,
    ) -> Result<Applied, SyncError> {
        Err(unavailable())
    }

    async fn report_activity(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _proof: SecretHash,
        _at_ms: u64,
    ) -> Result<(), SyncError> {
        Err(unavailable())
    }

    async fn release_task(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _releaser: Releaser,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        Err(unavailable())
    }

    async fn cancel_task(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _cancellation: &Cancellation,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<ClosedTask, SyncError> {
        Err(unavailable())
    }

    async fn start_work(
        &self,
        _project: &ProjectAccess,
        _work: Work,
    ) -> Result<Started, SyncError> {
        Err(unavailable())
    }

    async fn create_token(&self, _token: NewToken) -> Result<Token, SyncError> {
        Err(unavailable())
    }

    async fn list_tokens(&self, _github_id: u64) -> Result<Vec<Token>, SyncError> {
        Err(unavailable())
    }

    async fn revoke_token(&self, _github_id: u64, _token_id: &str) -> Result<(), SyncError> {
        Err(unavailable())
    }

    async fn revoke_all_tokens(&self, _github_id: u64) -> Result<(), SyncError> {
        Err(unavailable())
    }

    async fn members(&self, _project: &ProjectAccess, _now_ms: u64) -> Result<Members, SyncError> {
        Err(unavailable())
    }

    async fn member_logins(&self, _project: &ProjectAccess) -> Result<Vec<KnownLogin>, SyncError> {
        Err(unavailable())
    }

    async fn invite(
        &self,
        _project: &ProjectAccess,
        _invitation: Invitation,
    ) -> Result<Invitation, SyncError> {
        Err(unavailable())
    }

    async fn revoke_invitation(
        &self,
        _project: &ProjectAccess,
        _id: &InvitationId,
        _now_ms: u64,
    ) -> Result<(), SyncError> {
        Err(unavailable())
    }

    async fn invitations(&self, _invitee: u64, _now_ms: u64) -> Result<Vec<Received>, SyncError> {
        Err(unavailable())
    }

    async fn accept_invitation(
        &self,
        _invitee: u64,
        _id: &InvitationId,
        _now_ms: u64,
    ) -> Result<Project, SyncError> {
        Err(unavailable())
    }

    async fn decline_invitation(
        &self,
        _invitee: u64,
        _id: &InvitationId,
        _now_ms: u64,
    ) -> Result<(), SyncError> {
        Err(unavailable())
    }

    async fn remove_member(
        &self,
        _project: &ProjectAccess,
        _departing: u64,
        _actor: &Account,
        _at_ms: u64,
    ) -> Result<Departure, SyncError> {
        Err(unavailable())
    }

    async fn transfer_ownership(
        &self,
        _project: &ProjectAccess,
        _heir: u64,
    ) -> Result<(), SyncError> {
        Err(unavailable())
    }

    async fn project_heads(&self) -> Result<Vec<ProjectHead>, SyncError> {
        Err(unavailable())
    }

    async fn onboarding_funnel(&self, _window: Window) -> Result<OnboardingFunnel, SyncError> {
        Err(unavailable())
    }

    async fn insert_notice(
        &self,
        _project: &ProjectAccess,
        _key: NoticeKey,
        _due_at_ms: u64,
        _now_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn due_notices(&self, _now_ms: u64, _limit: usize) -> Result<Vec<DueNotice>, SyncError> {
        Err(unavailable())
    }

    async fn finish_notice(
        &self,
        _project: &ProjectAccess,
        _key: NoticeKey,
        _ending: NoticeEnding,
        _now_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn reschedule_notice(
        &self,
        _project: &ProjectAccess,
        _key: NoticeKey,
        _due_at_ms: u64,
        _now_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn due_closures(
        &self,
        _now_ms: u64,
        _limit: usize,
    ) -> Result<Vec<DueNotice<ClosureKey>>, SyncError> {
        Err(unavailable())
    }

    async fn finish_closure(
        &self,
        _project: &ProjectAccess,
        _key: ClosureKey,
        _ending: NoticeEnding,
        _now_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn reschedule_closure(
        &self,
        _project: &ProjectAccess,
        _key: ClosureKey,
        _due_at_ms: u64,
        _now_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn insert_stale_notice(
        &self,
        _project: &ProjectAccess,
        _key: StaleKey,
        _due_at_ms: u64,
        _now_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn due_stale_notices(
        &self,
        _now_ms: u64,
        _limit: usize,
    ) -> Result<Vec<DueNotice<StaleKey>>, SyncError> {
        Err(unavailable())
    }

    async fn finish_stale_notice(
        &self,
        _project: &ProjectAccess,
        _key: StaleKey,
        _ending: NoticeEnding,
        _now_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn reschedule_stale_notice(
        &self,
        _project: &ProjectAccess,
        _key: StaleKey,
        _due_at_ms: u64,
        _now_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn undelivered_notices(&self, _project: &ProjectAccess) -> Result<u64, SyncError> {
        Err(unavailable())
    }

    async fn other_claims(
        &self,
        _project: &ProjectAccess,
        _handled: u64,
        _staleness: Staleness,
        _limit: usize,
    ) -> Result<OtherClaims, SyncError> {
        Err(unavailable())
    }

    async fn account_waits(
        &self,
        _project: &ProjectAccess,
        _login: &str,
        _limit: usize,
    ) -> Result<AccountWaits, SyncError> {
        Err(unavailable())
    }

    async fn next_waits(&self, _limit: usize) -> Result<Vec<NextWait>, SyncError> {
        Err(unavailable())
    }

    async fn end_date_wait(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _now_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn next_claim_releases(
        &self,
        _stale_after_ms: u64,
        _limit: usize,
    ) -> Result<Vec<NextRelease>, SyncError> {
        Err(unavailable())
    }

    async fn advance_claim_release(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _staleness: Staleness,
    ) -> Result<Option<ReleaseStep>, SyncError> {
        Err(unavailable())
    }

    async fn claim_warnings(
        &self,
        _project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, u64>, SyncError> {
        Err(unavailable())
    }

    async fn empty_milestones(
        &self,
        _project: &ProjectAccess,
    ) -> Result<Vec<EmptyMilestone>, SyncError> {
        Err(unavailable())
    }

    async fn next_closing_checks(&self, _limit: usize) -> Result<Vec<NextCheck>, SyncError> {
        Err(unavailable())
    }

    async fn file_closing_check(
        &self,
        _project: &ProjectAccess,
        _milestone: u64,
        _now_ms: u64,
    ) -> Result<Option<u64>, SyncError> {
        Err(unavailable())
    }

    async fn released_tasks(
        &self,
        _project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, ReleasedTask>, SyncError> {
        Err(unavailable())
    }

    async fn followed_tasks(
        &self,
        _project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, Followed>, SyncError> {
        Err(unavailable())
    }

    async fn insert_wait_notice(
        &self,
        _project: &ProjectAccess,
        _key: WaitKey,
        _now_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn next_wait_notices(&self, _limit: usize) -> Result<Vec<DueNotice<WaitKey>>, SyncError> {
        Err(unavailable())
    }

    async fn change_wait_notice(
        &self,
        _project: &ProjectAccess,
        _key: WaitKey,
        _change: NoticeChange,
        _now_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn sent_wait_notices(
        &self,
        _recipient_github_id: u64,
        _after_ms: u64,
    ) -> Result<Vec<SentWait>, SyncError> {
        Err(unavailable())
    }

    async fn insert_decision_digest(
        &self,
        _project: &ProjectAccess,
        _key: DigestKey,
        _due_at_ms: u64,
        _now_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn decision_digests(
        &self,
        _project: &ProjectAccess,
    ) -> Result<Vec<Notice<DigestKey>>, SyncError> {
        Err(unavailable())
    }

    async fn due_decision_digests(
        &self,
        _now_ms: u64,
        _limit: usize,
    ) -> Result<Vec<DueNotice<DigestKey>>, SyncError> {
        Err(unavailable())
    }

    async fn change_decision_digest(
        &self,
        _project: &ProjectAccess,
        _key: DigestKey,
        _change: NoticeChange,
        _now_ms: u64,
    ) -> Result<bool, SyncError> {
        Err(unavailable())
    }

    async fn authenticate(
        &self,
        _hash: SecretHash,
        _now_ms: u64,
    ) -> Result<Option<AuthenticatedToken>, SyncError> {
        self.authenticates
            .clone()
            .map(|account| AuthenticatedToken {
                account,
                project_key: None,
            })
            .map(Some)
            .ok_or_else(unavailable)
    }

    async fn add_roster_member(
        &self,
        _login: &str,
        _now_ms: u64,
    ) -> Result<RosterMember, SyncError> {
        Err(unavailable())
    }

    async fn roster(&self) -> Result<Vec<RosterMember>, SyncError> {
        Err(unavailable())
    }

    async fn remove_roster_member(&self, _id: u64) -> Result<(), SyncError> {
        Err(unavailable())
    }

    async fn create_roster_token(&self, _token: NewToken) -> Result<Token, SyncError> {
        Err(unavailable())
    }

    async fn report_worker(
        &self,
        _github_id: u64,
        _report: WorkerReport,
        _now_ms: u64,
    ) -> Result<Reported, SyncError> {
        Err(unavailable())
    }

    async fn workers(&self, _github_id: u64) -> Result<Vec<Reported>, SyncError> {
        Err(unavailable())
    }

    async fn worker_claims(&self, _github_id: u64) -> Result<Vec<WorkerClaim>, SyncError> {
        Err(unavailable())
    }

    async fn remove_worker(
        &self,
        _github_id: u64,
        _name: &str,
        _now_ms: u64,
    ) -> Result<(), SyncError> {
        Err(unavailable())
    }

    async fn report_usage(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _report: UsageReport,
        _reporter: &Account,
        _at_ms: u64,
    ) -> Result<UsageChange, SyncError> {
        Err(unavailable())
    }

    async fn remove_usage(
        &self,
        _project: &ProjectAccess,
        _number: u64,
        _source: (u64, &str),
    ) -> Result<UsageChange, SyncError> {
        Err(unavailable())
    }

    async fn task_usage(
        &self,
        _project: &ProjectAccess,
        _number: u64,
    ) -> Result<Vec<SourceUsage>, SyncError> {
        Err(unavailable())
    }

    async fn milestone_usage(
        &self,
        _project: &ProjectAccess,
        _number: u64,
    ) -> Result<MilestoneUsage, SyncError> {
        Err(unavailable())
    }
}
