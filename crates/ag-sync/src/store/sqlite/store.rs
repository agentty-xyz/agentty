//! The store itself: its file, its transactions, and the port over them.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use ag_sqlite::{OpenOptions, OperationLabels};
use ag_sync_types::block::Request as BlockRequest;
use ag_sync_types::decision_change::PersonAnswer;
use ag_sync_types::decision_record::{AgentDecision, DecisionRecord, RuleDraft};
use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::funnel::OnboardingFunnel;
use ag_sync_types::human_input::Topic;
use ag_sync_types::idea::Idea;
use ag_sync_types::milestone::Placement;
use ag_sync_types::model::{DoneWork, MilestoneStatus, RoadmapScope, StandingDecision};
use ag_sync_types::proposal::{Proposal, Snapshot as ProposalSnapshot};
use ag_sync_types::review::{Lens, ReviewRecord, ReviewSchedule, Schedule};
use ag_sync_types::roadmap::{RoadmapLimits, RoadmapRead};
use ag_sync_types::usage::{MilestoneUsage, SourceUsage, UsageReport};
use ag_sync_types::worker::WorkerReport;
use async_trait::async_trait;
use sqlx::SqlitePool;
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteSynchronous;

use super::SqliteError;
use super::row::Snapshot;
use super::scope::Scope;
use super::session::{Mode, Session, snapshot};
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
use crate::store::memory::MemoryStore;
use crate::store::{
    Acceptance, Accepted, AnswerRecorded, Changes, Claimed, ClosedTask, Costed, Edited,
    FinishedSpike, Listed, MilestoneLimits, MilestoneView, NewMilestone, NewTask, Noted, Overview,
    PlannedTask, Recovered, Releaser, ReviewFound, Searched, Seed, Started, Status, StatusLimits,
    Store, TakenIdea, TaskView,
};

/// The migrations that create and change the file's tables.
static MIGRATOR: Migrator = sqlx::migrate!("./migrations/sqlite");

/// How the file is opened. A writer waits this long for the write lock, so
/// simultaneous operations take turns rather than fail. `Full` makes every
/// commit durable before it answers.
const OPEN_OPTIONS: OpenOptions = OpenOptions {
    busy_timeout: Duration::from_secs(30),
    labels: OperationLabels {
        check_migrations: "sync.sqlite.check_migrations",
        connect: "sync.sqlite.connect",
        create: "sync.sqlite.create",
        migrate: "sync.sqlite.migrate",
    },
    max_connections: 4,
    // The operator chooses the file and its permissions.
    private: false,
    synchronous: SqliteSynchronous::Full,
};

/// Everything Sync keeps, in a `SQLite` file.
#[derive(Clone, Debug)]
pub struct SqliteStore {
    pub(super) pool: SqlitePool,
}

impl SqliteStore {
    /// Opens the store in the file at `path`, creating the file and its
    /// directory when they are missing and migrating its tables. An existing
    /// file keeps what it holds and its permissions. Several stores, in this
    /// process or others, may open one file: their writes take turns. A path of
    /// `:memory:` is a store that lives with this one.
    ///
    /// # Errors
    ///
    /// Returns an error when the directory or the file cannot be created or
    /// opened, or a migration fails.
    pub async fn open(path: &Path) -> Result<Self, SqliteError> {
        let pool = ag_sqlite::open(path, &MIGRATOR, OPEN_OPTIONS).await?;

        Ok(Self { pool })
    }

    /// Begins the transaction of one operation, and returns an in-memory
    /// store over what `scope` names: the rows the operation reads and
    /// changes.
    async fn begin(&self, scope: Scope, mode: Mode) -> Result<(MemoryStore, Session), SqliteError> {
        let mut transaction = match mode {
            Mode::Read => ag_sqlite::begin_read(&self.pool).await?,
            Mode::Write => ag_sqlite::begin_write(&self.pool).await?,
        };
        let state = scope.load(&mut transaction).await?;
        let before = match mode {
            Mode::Read => Snapshot::default(),
            Mode::Write => snapshot(&state)?,
        };

        Ok((
            MemoryStore::from_state(state),
            Session {
                before,
                mode,
                transaction,
            },
        ))
    }
}

/// Runs the operation `$method` of the in-memory store over the rows `$scope`
/// names, in a transaction of mode `$mode`, and keeps what a write changed.
macro_rules! delegate {
    ($store:ident, $scope:expr, $mode:expr, $method:ident($($argument:expr),* $(,)?)) => {{
        let (memory, session) = $store.begin($scope, $mode).await?;
        let answer = memory.$method($($argument),*).await;

        session.end(memory, answer).await
    }};
}

#[async_trait]
impl Store for SqliteStore {
    async fn create_project(&self, project: Project, seed: Seed) -> Result<Project, SyncError> {
        delegate!(
            self,
            Scope::key(project.id.key.as_str()),
            Mode::Write,
            create_project(project, seed)
        )
    }

    async fn create_project_in_quota(
        &self,
        project: Project,
        seed: Seed,
    ) -> Result<Project, SyncError> {
        delegate!(
            self,
            Scope::creation(&project),
            Mode::Write,
            create_project_in_quota(project, seed)
        )
    }

    async fn list_projects(
        &self,
        member: u64,
        staleness: Staleness,
    ) -> Result<Vec<Listed>, SyncError> {
        delegate!(
            self,
            Scope::member(member),
            Mode::Read,
            list_projects(member, staleness)
        )
    }

    async fn member_projects(&self, member: u64) -> Result<Vec<Project>, SyncError> {
        delegate!(
            self,
            Scope::member(member),
            Mode::Read,
            member_projects(member)
        )
    }

    async fn find_project(
        &self,
        member: u64,
        key: &ProjectKey,
    ) -> Result<Option<Project>, SyncError> {
        delegate!(
            self,
            Scope::key(key.as_str()),
            Mode::Read,
            find_project(member, key)
        )
    }

    async fn overview(
        &self,
        project: &ProjectAccess,
        closed_limit: usize,
        event_limit: usize,
        staleness: Staleness,
    ) -> Result<Overview, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            overview(project, closed_limit, event_limit, staleness)
        )
    }

    async fn recent_spike_outcomes(
        &self,
        project: &ProjectAccess,
        limit: usize,
    ) -> Result<Vec<FinishedSpike>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            recent_spike_outcomes(project, limit)
        )
    }

    async fn status(
        &self,
        project: &ProjectAccess,
        limits: StatusLimits,
        staleness: Staleness,
    ) -> Result<Status, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            status(project, limits, staleness)
        )
    }

    async fn roadmap(
        &self,
        project: &ProjectAccess,
        scope: RoadmapScope,
        done: Option<DoneWork>,
        limits: RoadmapLimits,
        staleness: Staleness,
    ) -> Result<RoadmapRead, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            roadmap(project, scope, done, limits, staleness)
        )
    }

    async fn task(
        &self,
        project: &ProjectAccess,
        number: u64,
        event_limit: Option<usize>,
    ) -> Result<TaskView, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            task(project, number, event_limit)
        )
    }

    async fn search(
        &self,
        project: &ProjectAccess,
        query: &SearchQuery,
    ) -> Result<Searched, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            search(project, query)
        )
    }

    async fn open_embeddings(
        &self,
        project: &ProjectAccess,
        model: &str,
    ) -> Result<Vec<Embedded>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            open_embeddings(project, model)
        )
    }

    async fn finished_spikes(
        &self,
        project: &ProjectAccess,
        model: Option<&str>,
    ) -> Result<Vec<Finished>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            finished_spikes(project, model)
        )
    }

    async fn review_found(
        &self,
        project: &ProjectAccess,
        model: Option<&str>,
    ) -> Result<ReviewFound, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            review_found(project, model)
        )
    }

    async fn pending_embeddings(
        &self,
        model: &str,
        after: Option<&Position>,
        limit: usize,
    ) -> Result<Vec<Pending>, SyncError> {
        delegate!(
            self,
            Scope::all(),
            Mode::Read,
            pending_embeddings(model, after, limit)
        )
    }

    async fn store_embedding(
        &self,
        pending: &Pending,
        model: &str,
        vector: &[f32],
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::key(&pending.position.project),
            Mode::Write,
            store_embedding(pending, model, vector)
        )
    }

    async fn changes(
        &self,
        project: &ProjectAccess,
        after: u64,
        limit: usize,
    ) -> Result<Changes, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            changes(project, after, limit)
        )
    }

    async fn create_task(
        &self,
        project: &ProjectAccess,
        task: NewTask,
    ) -> Result<Costed<TaskEntry>, SyncError> {
        delegate!(
            self,
            Scope::project(project).with_workers(task.creator.github_id),
            Mode::Write,
            create_task(project, task)
        )
    }

    async fn create_tasks(
        &self,
        project: &ProjectAccess,
        tasks: Vec<PlannedTask>,
    ) -> Result<Costed<Vec<TaskEntry>>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            create_tasks(project, tasks)
        )
    }

    async fn set_task_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        milestone: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            set_task_milestone(project, number, milestone, actor, at_ms)
        )
    }

    async fn change_task_dependencies(
        &self,
        project: &ProjectAccess,
        number: u64,
        change: DependencyChange,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Costed<TaskEntry>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            change_task_dependencies(project, number, change, actor, session, at_ms)
        )
    }

    async fn change_task_links(
        &self,
        project: &ProjectAccess,
        number: u64,
        change: LinkChange,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            change_task_links(project, number, change, actor, session, at_ms)
        )
    }

    async fn edit_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: EditRequest,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Edited, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            edit_task(project, number, request, actor, session, at_ms)
        )
    }

    async fn change_task_kind(
        &self,
        project: &ProjectAccess,
        number: u64,
        change: KindChange,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            change_task_kind(project, number, change, actor, session, at_ms)
        )
    }

    async fn set_task_repository(
        &self,
        project: &ProjectAccess,
        number: u64,
        requested: &str,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            set_task_repository(project, number, requested, actor, session, at_ms)
        )
    }

    async fn change_repositories(
        &self,
        project: &ProjectAccess,
        (add, remove): (&[String], &[String]),
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Project, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            change_repositories(project, (add, remove), actor, session, at_ms)
        )
    }

    async fn decisions(&self, project: &ProjectAccess) -> Result<Vec<StandingDecision>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            decisions(project)
        )
    }

    async fn set_decision(
        &self,
        project: &ProjectAccess,
        (topic, text): (Topic, &str),
        actor: &Account,
        at_ms: u64,
    ) -> Result<StandingDecision, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            set_decision(project, (topic, text), actor, at_ms)
        )
    }

    async fn revoke_decision(
        &self,
        project: &ProjectAccess,
        topic: Topic,
        actor: &Account,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            revoke_decision(project, topic, actor, at_ms)
        )
    }

    async fn set_agents_decide(
        &self,
        project: &ProjectAccess,
        on: bool,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Project, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            set_agents_decide(project, on, actor, at_ms)
        )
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
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            record_agent_decision(project, number, proof, decision, actor, at_ms)
        )
    }

    async fn decision_records(
        &self,
        project: &ProjectAccess,
        query: DecisionQuery,
    ) -> Result<Vec<DecisionRecord>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            decision_records(project, query)
        )
    }

    async fn recent_agent_decisions(
        &self,
        project: &ProjectAccess,
        query: RecentQuery<'_>,
    ) -> Result<RecentDecisions, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            recent_agent_decisions(project, query)
        )
    }

    async fn digest_decisions(
        &self,
        project: &ProjectAccess,
        query: DigestQuery,
    ) -> Result<DigestDecisions, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            digest_decisions(project, query)
        )
    }

    async fn set_rule(
        &self,
        project: &ProjectAccess,
        draft: RuleDraft,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            set_rule(project, draft, actor, at_ms)
        )
    }

    async fn revoke_rule(
        &self,
        project: &ProjectAccess,
        seq: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            revoke_rule(project, seq, actor, at_ms)
        )
    }

    async fn pending_decision_embeddings(
        &self,
        model: &str,
        after: Option<&Position>,
        limit: usize,
    ) -> Result<Vec<PendingDecision>, SyncError> {
        delegate!(
            self,
            Scope::all(),
            Mode::Read,
            pending_decision_embeddings(model, after, limit)
        )
    }

    async fn store_decision_embedding(
        &self,
        pending: &PendingDecision,
        model: &str,
        vector: &[f32],
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::key(&pending.position.project),
            Mode::Write,
            store_decision_embedding(pending, model, vector)
        )
    }

    async fn earlier_decisions(
        &self,
        project: &ProjectAccess,
        query: EarlierQuery<'_>,
    ) -> Result<Vec<Compared>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            earlier_decisions(project, query)
        )
    }

    async fn review_schedules(
        &self,
        project: &ProjectAccess,
    ) -> Result<Vec<ReviewSchedule>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            review_schedules(project)
        )
    }

    async fn set_review_schedule(
        &self,
        project: &ProjectAccess,
        schedule: &Schedule,
        actor: &Account,
        at_ms: u64,
    ) -> Result<ReviewSchedule, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            set_review_schedule(project, schedule, actor, at_ms)
        )
    }

    async fn remove_review_schedule(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        actor: &Account,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            remove_review_schedule(project, lens, actor, at_ms)
        )
    }

    async fn apply_review_preset(
        &self,
        project: &ProjectAccess,
        milestone: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Vec<ReviewSchedule>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            apply_review_preset(project, milestone, actor, at_ms)
        )
    }

    async fn review_records(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        limit: usize,
    ) -> Result<Vec<ReviewRecord>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            review_records(project, lens, limit)
        )
    }

    async fn review_standing(&self, project: &ProjectAccess) -> Result<Vec<Standing>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            review_standing(project)
        )
    }

    async fn due_reviews(&self, now_ms: u64, limit: usize) -> Result<Vec<Due>, SyncError> {
        delegate!(self, Scope::all(), Mode::Read, due_reviews(now_ms, limit))
    }

    async fn file_due_review(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        request: &Request,
        now_ms: u64,
    ) -> Result<Outcome, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            file_due_review(project, lens, request, now_ms)
        )
    }

    async fn lens_review(
        &self,
        project: &ProjectAccess,
        lens: Lens,
    ) -> Result<Option<Due>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            lens_review(project, lens)
        )
    }

    async fn file_requested_review(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        requester: &Requester,
        request: &Request,
        now_ms: u64,
    ) -> Result<Requested, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            file_requested_review(project, lens, requester, request, now_ms)
        )
    }

    async fn take_idea(&self, at_ms: u64) -> Result<Option<TakenIdea>, SyncError> {
        delegate!(self, Scope::all(), Mode::Write, take_idea(at_ms))
    }

    async fn recover_ideas(&self, now_ms: u64, lease_ms: u64) -> Result<Recovered, SyncError> {
        delegate!(
            self,
            Scope::all(),
            Mode::Write,
            recover_ideas(now_ms, lease_ms)
        )
    }

    async fn propose_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        run_ms: u64,
        proposal: &Proposal,
        at_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            propose_idea(project, id, run_ms, proposal, at_ms)
        )
    }

    async fn fail_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        run_ms: u64,
        reason: &str,
        at_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            fail_idea(project, id, run_ms, reason, at_ms)
        )
    }

    async fn accept_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        acceptance: Acceptance,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Accepted, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            accept_idea(project, id, acceptance, actor, at_ms)
        )
    }

    async fn reject_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        reason: &str,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Idea, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            reject_idea(project, id, reason, actor, at_ms)
        )
    }

    async fn proposal_snapshot(
        &self,
        project: &ProjectAccess,
    ) -> Result<ProposalSnapshot, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            proposal_snapshot(project)
        )
    }

    async fn submit_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        text: &str,
        submitter: &Account,
        at_ms: u64,
    ) -> Result<Idea, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            submit_idea(project, id, text, submitter, at_ms)
        )
    }

    async fn idea(&self, project: &ProjectAccess, id: &IdeaId) -> Result<Idea, SyncError> {
        delegate!(self, Scope::project(project), Mode::Read, idea(project, id))
    }

    async fn ideas(&self, project: &ProjectAccess, limit: usize) -> Result<Vec<Idea>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            ideas(project, limit)
        )
    }

    async fn set_task_blocked(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: BlockRequest,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<(TaskEntry, bool), SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            set_task_blocked(project, number, request, actor, session, at_ms)
        )
    }

    async fn record_human_input(
        &self,
        project: &ProjectAccess,
        number: u64,
        answer: &PersonAnswer,
        actor: &Account,
        at_ms: u64,
    ) -> Result<AnswerRecorded, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            record_human_input(project, number, answer, actor, at_ms)
        )
    }

    async fn milestones(&self, project: &ProjectAccess) -> Result<Vec<Milestone>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            milestones(project)
        )
    }

    async fn milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        limits: MilestoneLimits,
        staleness: Staleness,
    ) -> Result<MilestoneView, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            milestone(project, number, limits, staleness)
        )
    }

    async fn create_milestone(
        &self,
        project: &ProjectAccess,
        milestone: NewMilestone,
    ) -> Result<Milestone, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            create_milestone(project, milestone)
        )
    }

    async fn edit_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        edit: MilestoneEdit,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            edit_milestone(project, number, edit, actor, at_ms)
        )
    }

    async fn move_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        placement: Placement,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            move_milestone(project, number, placement, actor, session, at_ms)
        )
    }

    async fn change_milestone_dependencies(
        &self,
        project: &ProjectAccess,
        number: u64,
        change: DependencyChange,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            change_milestone_dependencies(project, number, change, actor, session, at_ms)
        )
    }

    async fn close_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        (status, criteria_met): (MilestoneStatus, Option<&[u64]>),
        actor: &Account,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            close_milestone(project, number, (status, criteria_met), actor, at_ms)
        )
    }

    async fn reopen_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            reopen_milestone(project, number, actor, at_ms)
        )
    }

    async fn claim_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: ClaimRequest,
    ) -> Result<Claimed, SyncError> {
        delegate!(
            self,
            Scope::project(project).with_workers(request.account.github_id),
            Mode::Write,
            claim_task(project, number, request)
        )
    }

    async fn add_note(
        &self,
        project: &ProjectAccess,
        number: u64,
        proof: SecretHash,
        actor: &Account,
        note: Note,
        at_ms: u64,
    ) -> Result<Noted, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            add_note(project, number, proof, actor, note, at_ms)
        )
    }

    async fn finish_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        proof: SecretHash,
        actor: &Account,
        finish: Finish,
        at_ms: u64,
    ) -> Result<ClosedTask, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            finish_task(project, number, proof, actor, finish, at_ms)
        )
    }

    async fn linked_tasks(
        &self,
        pull_request: &ClosedPullRequest,
        owners: &[u64],
    ) -> Result<Vec<LinkedTask>, SyncError> {
        delegate!(
            self,
            Scope::all(),
            Mode::Read,
            linked_tasks(pull_request, owners)
        )
    }

    async fn apply_pull_request(
        &self,
        project: &ProjectAccess,
        number: u64,
        pull_request: &ClosedPullRequest,
        at_ms: u64,
    ) -> Result<Applied, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            apply_pull_request(project, number, pull_request, at_ms)
        )
    }

    async fn report_activity(
        &self,
        project: &ProjectAccess,
        number: u64,
        proof: SecretHash,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            report_activity(project, number, proof, at_ms)
        )
    }

    async fn release_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        releaser: Releaser,
        actor: &Account,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            release_task(project, number, releaser, actor, at_ms)
        )
    }

    async fn cancel_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        cancellation: &Cancellation,
        actor: &Account,
        at_ms: u64,
    ) -> Result<ClosedTask, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            cancel_task(project, number, cancellation, actor, at_ms)
        )
    }

    async fn start_work(&self, project: &ProjectAccess, work: Work) -> Result<Started, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            start_work(project, work)
        )
    }

    async fn members(&self, project: &ProjectAccess, now_ms: u64) -> Result<Members, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            members(project, now_ms)
        )
    }

    async fn member_logins(&self, project: &ProjectAccess) -> Result<Vec<KnownLogin>, SyncError> {
        delegate!(
            self,
            Scope::project(project).with_member_logins(),
            Mode::Read,
            member_logins(project)
        )
    }

    async fn invite(
        &self,
        project: &ProjectAccess,
        invitation: Invitation,
    ) -> Result<Invitation, SyncError> {
        delegate!(
            self,
            Scope::invited(invitation.invitee, Some(project.project.key.as_str())),
            Mode::Write,
            invite(project, invitation)
        )
    }

    async fn revoke_invitation(
        &self,
        project: &ProjectAccess,
        id: &InvitationId,
        now_ms: u64,
    ) -> Result<(), SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            revoke_invitation(project, id, now_ms)
        )
    }

    async fn invitations(&self, invitee: u64, now_ms: u64) -> Result<Vec<Received>, SyncError> {
        delegate!(
            self,
            Scope::invited(invitee, None),
            Mode::Read,
            invitations(invitee, now_ms)
        )
    }

    async fn accept_invitation(
        &self,
        invitee: u64,
        id: &InvitationId,
        now_ms: u64,
    ) -> Result<Project, SyncError> {
        delegate!(
            self,
            Scope::invited(invitee, None),
            Mode::Write,
            accept_invitation(invitee, id, now_ms)
        )
    }

    async fn decline_invitation(
        &self,
        invitee: u64,
        id: &InvitationId,
        now_ms: u64,
    ) -> Result<(), SyncError> {
        delegate!(
            self,
            Scope::invited(invitee, None),
            Mode::Write,
            decline_invitation(invitee, id, now_ms)
        )
    }

    async fn remove_member(
        &self,
        project: &ProjectAccess,
        departing: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Departure, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            remove_member(project, departing, actor, at_ms)
        )
    }

    async fn transfer_ownership(
        &self,
        project: &ProjectAccess,
        heir: u64,
    ) -> Result<(), SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            transfer_ownership(project, heir)
        )
    }

    async fn project_heads(&self) -> Result<Vec<ProjectHead>, SyncError> {
        delegate!(self, Scope::all(), Mode::Read, project_heads())
    }

    async fn onboarding_funnel(&self, window: Window) -> Result<OnboardingFunnel, SyncError> {
        delegate!(self, Scope::all(), Mode::Read, onboarding_funnel(window))
    }

    async fn insert_notice(
        &self,
        project: &ProjectAccess,
        key: NoticeKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            insert_notice(project, key, due_at_ms, now_ms)
        )
    }

    async fn due_notices(&self, now_ms: u64, limit: usize) -> Result<Vec<DueNotice>, SyncError> {
        delegate!(self, Scope::all(), Mode::Read, due_notices(now_ms, limit))
    }

    async fn finish_notice(
        &self,
        project: &ProjectAccess,
        key: NoticeKey,
        ending: NoticeEnding,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            finish_notice(project, key, ending, now_ms)
        )
    }

    async fn reschedule_notice(
        &self,
        project: &ProjectAccess,
        key: NoticeKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            reschedule_notice(project, key, due_at_ms, now_ms)
        )
    }

    async fn due_closures(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<DueNotice<ClosureKey>>, SyncError> {
        delegate!(self, Scope::all(), Mode::Read, due_closures(now_ms, limit))
    }

    async fn finish_closure(
        &self,
        project: &ProjectAccess,
        key: ClosureKey,
        ending: NoticeEnding,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            finish_closure(project, key, ending, now_ms)
        )
    }

    async fn reschedule_closure(
        &self,
        project: &ProjectAccess,
        key: ClosureKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            reschedule_closure(project, key, due_at_ms, now_ms)
        )
    }

    async fn insert_stale_notice(
        &self,
        project: &ProjectAccess,
        key: StaleKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            insert_stale_notice(project, key, due_at_ms, now_ms)
        )
    }

    async fn due_stale_notices(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<DueNotice<StaleKey>>, SyncError> {
        delegate!(
            self,
            Scope::all(),
            Mode::Read,
            due_stale_notices(now_ms, limit)
        )
    }

    async fn finish_stale_notice(
        &self,
        project: &ProjectAccess,
        key: StaleKey,
        ending: NoticeEnding,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            finish_stale_notice(project, key, ending, now_ms)
        )
    }

    async fn reschedule_stale_notice(
        &self,
        project: &ProjectAccess,
        key: StaleKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            reschedule_stale_notice(project, key, due_at_ms, now_ms)
        )
    }

    async fn undelivered_notices(&self, project: &ProjectAccess) -> Result<u64, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            undelivered_notices(project)
        )
    }

    async fn other_claims(
        &self,
        project: &ProjectAccess,
        handled: u64,
        staleness: Staleness,
        limit: usize,
    ) -> Result<OtherClaims, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            other_claims(project, handled, staleness, limit)
        )
    }

    async fn account_waits(
        &self,
        project: &ProjectAccess,
        login: &str,
        limit: usize,
    ) -> Result<AccountWaits, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            account_waits(project, login, limit)
        )
    }

    async fn next_waits(&self, limit: usize) -> Result<Vec<NextWait>, SyncError> {
        delegate!(self, Scope::all(), Mode::Read, next_waits(limit))
    }

    async fn end_date_wait(
        &self,
        project: &ProjectAccess,
        number: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            end_date_wait(project, number, now_ms)
        )
    }

    async fn next_claim_releases(
        &self,
        stale_after_ms: u64,
        limit: usize,
    ) -> Result<Vec<NextRelease>, SyncError> {
        delegate!(
            self,
            Scope::all(),
            Mode::Read,
            next_claim_releases(stale_after_ms, limit)
        )
    }

    async fn advance_claim_release(
        &self,
        project: &ProjectAccess,
        number: u64,
        staleness: Staleness,
    ) -> Result<Option<ReleaseStep>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            advance_claim_release(project, number, staleness)
        )
    }

    async fn claim_warnings(
        &self,
        project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, u64>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            claim_warnings(project)
        )
    }

    async fn empty_milestones(
        &self,
        project: &ProjectAccess,
    ) -> Result<Vec<EmptyMilestone>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            empty_milestones(project)
        )
    }

    async fn next_closing_checks(&self, limit: usize) -> Result<Vec<NextCheck>, SyncError> {
        delegate!(self, Scope::all(), Mode::Read, next_closing_checks(limit))
    }

    async fn file_closing_check(
        &self,
        project: &ProjectAccess,
        milestone: u64,
        now_ms: u64,
    ) -> Result<Option<u64>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            file_closing_check(project, milestone, now_ms)
        )
    }

    async fn released_tasks(
        &self,
        project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, ReleasedTask>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            released_tasks(project)
        )
    }

    async fn followed_tasks(
        &self,
        project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, Followed>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            followed_tasks(project)
        )
    }

    async fn insert_wait_notice(
        &self,
        project: &ProjectAccess,
        key: WaitKey,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            insert_wait_notice(project, key, now_ms)
        )
    }

    async fn next_wait_notices(&self, limit: usize) -> Result<Vec<DueNotice<WaitKey>>, SyncError> {
        delegate!(self, Scope::all(), Mode::Read, next_wait_notices(limit))
    }

    async fn change_wait_notice(
        &self,
        project: &ProjectAccess,
        key: WaitKey,
        change: NoticeChange,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            change_wait_notice(project, key, change, now_ms)
        )
    }

    async fn sent_wait_notices(
        &self,
        recipient_github_id: u64,
        after_ms: u64,
    ) -> Result<Vec<SentWait>, SyncError> {
        delegate!(
            self,
            Scope::all(),
            Mode::Read,
            sent_wait_notices(recipient_github_id, after_ms)
        )
    }

    async fn insert_decision_digest(
        &self,
        project: &ProjectAccess,
        key: DigestKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            insert_decision_digest(project, key, due_at_ms, now_ms)
        )
    }

    async fn decision_digests(
        &self,
        project: &ProjectAccess,
    ) -> Result<Vec<Notice<DigestKey>>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            decision_digests(project)
        )
    }

    async fn due_decision_digests(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<DueNotice<DigestKey>>, SyncError> {
        delegate!(
            self,
            Scope::all(),
            Mode::Read,
            due_decision_digests(now_ms, limit)
        )
    }

    async fn change_decision_digest(
        &self,
        project: &ProjectAccess,
        key: DigestKey,
        change: NoticeChange,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            change_decision_digest(project, key, change, now_ms)
        )
    }

    async fn create_token(&self, token: NewToken) -> Result<Token, SyncError> {
        delegate!(
            self,
            Scope::account(token.token.account.github_id),
            Mode::Write,
            create_token(token)
        )
    }

    async fn list_tokens(&self, github_id: u64) -> Result<Vec<Token>, SyncError> {
        delegate!(
            self,
            Scope::account(github_id),
            Mode::Read,
            list_tokens(github_id)
        )
    }

    async fn revoke_token(&self, github_id: u64, token_id: &str) -> Result<(), SyncError> {
        delegate!(
            self,
            Scope::account(github_id),
            Mode::Write,
            revoke_token(github_id, token_id)
        )
    }

    async fn revoke_all_tokens(&self, github_id: u64) -> Result<(), SyncError> {
        delegate!(
            self,
            Scope::account(github_id),
            Mode::Write,
            revoke_all_tokens(github_id)
        )
    }

    async fn authenticate(
        &self,
        hash: SecretHash,
        now_ms: u64,
    ) -> Result<Option<AuthenticatedToken>, SyncError> {
        delegate!(
            self,
            Scope::token(&hash),
            Mode::Write,
            authenticate(hash, now_ms)
        )
    }

    async fn add_roster_member(&self, login: &str, now_ms: u64) -> Result<RosterMember, SyncError> {
        delegate!(
            self,
            Scope::roster(),
            Mode::Write,
            add_roster_member(login, now_ms)
        )
    }

    async fn roster(&self) -> Result<Vec<RosterMember>, SyncError> {
        delegate!(self, Scope::roster(), Mode::Read, roster())
    }

    async fn remove_roster_member(&self, id: u64) -> Result<(), SyncError> {
        delegate!(
            self,
            Scope::roster_member(id),
            Mode::Write,
            remove_roster_member(id)
        )
    }

    async fn create_roster_token(&self, token: NewToken) -> Result<Token, SyncError> {
        delegate!(
            self,
            Scope::roster_account(token.token.account.github_id),
            Mode::Write,
            create_roster_token(token)
        )
    }

    async fn report_worker(
        &self,
        github_id: u64,
        report: WorkerReport,
        now_ms: u64,
    ) -> Result<Reported, SyncError> {
        delegate!(
            self,
            Scope::workers(github_id),
            Mode::Write,
            report_worker(github_id, report, now_ms)
        )
    }

    async fn workers(&self, github_id: u64) -> Result<Vec<Reported>, SyncError> {
        delegate!(
            self,
            Scope::workers(github_id),
            Mode::Read,
            workers(github_id)
        )
    }

    async fn worker_claims(&self, github_id: u64) -> Result<Vec<WorkerClaim>, SyncError> {
        delegate!(
            self,
            Scope::member(github_id),
            Mode::Read,
            worker_claims(github_id)
        )
    }

    async fn remove_worker(
        &self,
        github_id: u64,
        name: &str,
        now_ms: u64,
    ) -> Result<(), SyncError> {
        delegate!(
            self,
            Scope::workers(github_id),
            Mode::Write,
            remove_worker(github_id, name, now_ms)
        )
    }

    async fn report_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
        report: UsageReport,
        reporter: &Account,
        at_ms: u64,
    ) -> Result<UsageChange, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            report_usage(project, number, report, reporter, at_ms)
        )
    }

    async fn remove_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
        source: (u64, &str),
    ) -> Result<UsageChange, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Write,
            remove_usage(project, number, source)
        )
    }

    async fn task_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
    ) -> Result<Vec<SourceUsage>, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            task_usage(project, number)
        )
    }

    async fn milestone_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
    ) -> Result<MilestoneUsage, SyncError> {
        delegate!(
            self,
            Scope::project(project),
            Mode::Read,
            milestone_usage(project, number)
        )
    }
}
