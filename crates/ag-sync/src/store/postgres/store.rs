//! The store itself: its pool, its connection, and every method of the
//! [`Store`] port.

use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;
use std::time::Duration;

use ag_sync_types::block::Request as BlockRequest;
use ag_sync_types::checkpoint::OpenGraph;
use ag_sync_types::decision::{outdated, sort};
use ag_sync_types::decision_record::{
    AgentDecision, DecisionRecord, Kept, RuleDraft, stays_settled,
};
use ag_sync_types::dependency::{Edge, Status as RuleStatus};
use ag_sync_types::edit::{Current, Request as EditRequest};
use ag_sync_types::funnel::OnboardingFunnel;
use ag_sync_types::human_input;
use ag_sync_types::human_input::{Topic, When};
use ag_sync_types::idea::Idea;
use ag_sync_types::limit::{TASK_DEPENDENTS, TASK_FOLLOW_UPS};
use ag_sync_types::model::{
    DoneWork, EventKind, HumanInputRecorded, MilestoneStatus, RoadmapScope, SpikeOutcome,
    StandingDecision, TaskKind, TaskState,
};
use ag_sync_types::proposal::{Proposal, Snapshot};
use ag_sync_types::review::{Lens, ReviewRecord, ReviewSchedule, Schedule};
use ag_sync_types::roadmap::{OpenRead, RoadmapLimits, RoadmapRead, StateCount};
use ag_sync_types::usage::{MilestoneUsage, SourceUsage, UsageReport};
use ag_sync_types::worker::WorkerReport;
use async_trait::async_trait;
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, Postgres, Transaction};

use crate::domain::account::Account;
use crate::domain::automatic_release::{AutomaticRelease, ReleasedTask};
use crate::domain::block_wait::KnownLogin;
use crate::domain::claim::{
    self, ClaimDecision, ClaimRequest, NextRelease, Note, OtherClaims, QuietClaim, ReleaseStep,
};
use crate::domain::decision_record::{self, DecisionQuery, RecentDecisions, RecentQuery};
use crate::domain::dependency::{self, DependencyChange};
use crate::domain::earlier_decision::{Compared, EarlierQuery};
use crate::domain::empty_milestone::{self, EmptyMilestone, NextCheck};
use crate::domain::event::Subject;
use crate::domain::funnel::Window;
use crate::domain::idea::{IdeaId, Recovery};
use crate::domain::link::{self, LinkChange};
use crate::domain::member::{self, Departure, Invitation, InvitationId, Members, Received};
use crate::domain::milestone::{self, Milestone, MilestoneEdit};
use crate::domain::notice::{
    self, ClosureKey, DigestKey, DueNotice, Notice, NoticeChange, NoticeEnding, NoticeKey,
    ProjectHead, StaleKey, WaitKey,
};
use crate::domain::project::{Project, ProjectAccess, ProjectId, ProjectKey};
use crate::domain::pull_request::{
    Applied, ClosedPullRequest, LinkedTask, Outcome as PullRequestOutcome,
};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::related::{Basis, Embedded, Filed, Finished};
use crate::domain::repair::{self, Followed};
use crate::domain::review::{Due, Facts, Outcome, Request, Requested, Requester, Standing};
use crate::domain::roster::RosterMember;
use crate::domain::search::{SearchQuery, Searchable};
use crate::domain::secret::SecretHash;
use crate::domain::task::{
    self, Cancellation, Finish, KindChange, Staleness, TaskEntry, TaskStatus,
};
use crate::domain::token::{self, AuthenticatedToken, NewToken, Token};
use crate::domain::usage::UsageChange;
use crate::domain::wait::{self, AccountWaits, NextWait, SentWait};
use crate::domain::work::{self, Start, Work};
use crate::domain::worker::{Reported, WorkerClaim};
use crate::domain::{checkpoint, decision, idea, project, repository, review, roadmap, usage};
use crate::embedding::{Pending, PendingDecision, Position, Source};
use crate::store::postgres::failure::{self, DatabaseFailure};
use crate::store::postgres::ledger::Ledger;
use crate::store::postgres::notice::count_undelivered;
use crate::store::postgres::record::{decision_columns, decision_of, entries, events};
use crate::store::postgres::{decided, invitation, record, roster, usage as usage_rows, worker};
use crate::store::{
    Acceptance, Accepted, Changes, Claimed, ClosedTask, Costed, Counts, Edited, Filing,
    FinishedSpike, Listed, MilestoneEntry, MilestoneLimits, MilestoneView, NewMilestone, NewTask,
    Noted, Overview, PlannedTask, Recovered, Releaser, ReviewFound, Searched, Seed, Started,
    Status, StatusLimits, StatusRead, Store, TakenIdea, TaskView,
};

/// The schema, embedded from the crate's `migrations` directory.
pub(super) static MIGRATOR: Migrator = sqlx::migrate!();

/// The onboarding funnel of the projects created in `[$1, $2)`: how many there
/// are and how many reach each later step, as
/// `ag_sync_types::funnel::reached` decides them for the in-memory store. A
/// seeded task is one whose `task_created` event happened at its project's
/// creation time.
const FUNNEL: &str =
    "SELECT count(*), count(*) FILTER (WHERE connected), count(*) FILTER (WHERE set_up), count(*) \
     FILTER (WHERE claimed), count(*) FILTER (WHERE done) FROM (SELECT EXISTS (SELECT 1 FROM \
     events e WHERE e.project_id = p.id AND (e.kind IN ('task_claimed', 'claim_taken_over') OR \
     e.session IS NOT NULL)) AS connected, EXISTS (SELECT 1 FROM events e WHERE e.project_id = \
     p.id AND e.kind = 'task_finished' AND EXISTS (SELECT 1 FROM events c WHERE c.project_id = \
     p.id AND c.kind = 'task_created' AND c.at_ms = p.created_at_ms AND c.task_number = \
     e.task_number)) AS set_up, EXISTS (SELECT 1 FROM events e WHERE e.project_id = p.id AND \
     e.kind = 'task_claimed' AND NOT EXISTS (SELECT 1 FROM events c WHERE c.project_id = p.id AND \
     c.kind = 'task_created' AND c.at_ms = p.created_at_ms AND c.task_number = e.task_number)) AS \
     claimed, EXISTS (SELECT 1 FROM events e WHERE e.project_id = p.id AND e.kind = \
     'task_finished' AND NOT EXISTS (SELECT 1 FROM events c WHERE c.project_id = p.id AND c.kind \
     = 'task_created' AND c.at_ms = p.created_at_ms AND c.task_number = e.task_number)) AS done \
     FROM projects p WHERE p.created_at_ms >= $1 AND p.created_at_ms < $2) funnel";

/// Most connections the store holds: enough for a service's traffic while
/// leaving room under the connection limit of a small database for a second
/// instance during a restart and for an operator's session.
const MAX_CONNECTIONS: u32 = 5;

/// Fewest connections the store keeps open: none, so that each connection
/// closes once it was unused for [`IDLE_TIMEOUT`]. This does not make the
/// database idle: the workers of a running service read it on a timer.
const MIN_CONNECTIONS: u32 = 0;

/// Longest wait for a connection, which includes opening one. A database
/// that paused wakes on its first connection and takes seconds to answer, so
/// the wait is long enough that the first request after a pause, or the
/// start of the service, waits for it instead of failing.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long an unused connection stays open before the store closes it:
/// short enough that the connections a burst of requests opened do not stay,
/// long enough that the next requests of the burst reuse them.
const IDLE_TIMEOUT: Duration = Duration::from_mins(5);

/// The read-only, repeatable-read transaction of a read.
pub(super) const BEGIN_READ: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY";

/// Everything Sync keeps, in Postgres.
pub struct PostgresStore {
    pub(super) pool: PgPool,
}

impl PostgresStore {
    /// Connects to the database at `url` and applies the migrations it
    /// lacks. The server needs the pgvector extension, which a migration
    /// creates. TLS is negotiated as the URL and the server allow; set
    /// `sslmode=require` or stronger in the URL to refuse a connection
    /// without it.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseFailure::InvalidUrl`] for a URL that is not a
    /// Postgres URL, without naming it, and the failure of connecting or
    /// migrating.
    pub async fn connect(url: &str) -> Result<Self, DatabaseFailure> {
        let options = PgConnectOptions::from_str(url).map_err(|_| DatabaseFailure::InvalidUrl)?;

        Self::connect_with(options).await
    }

    /// Connects with `options`, opening one connection to prove the
    /// database answers, and applies the migrations it lacks.
    ///
    /// # Errors
    ///
    /// Returns the failure of connecting or migrating.
    pub async fn connect_with(options: PgConnectOptions) -> Result<Self, DatabaseFailure> {
        let pool = PgPoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .min_connections(MIN_CONNECTIONS)
            .acquire_timeout(ACQUIRE_TIMEOUT)
            .idle_timeout(IDLE_TIMEOUT)
            .test_before_acquire(true)
            .connect_with(options.application_name("sync"))
            .await
            .map_err(DatabaseFailure::from)?;
        MIGRATOR
            .run(&pool)
            .await
            .map_err(|_| DatabaseFailure::Migration)?;

        Ok(Self { pool })
    }

    /// Closes every connection, waiting for the ones in use.
    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// Begins a read.
    async fn read(&self) -> Result<Transaction<'static, Postgres>, SyncError> {
        Ok(self.pool.begin_with(BEGIN_READ).await?)
    }

    /// Ends the planner's run that took the idea `id` at `run_ms` as
    /// `change` decides, under the project's lock, and appends `kind` as the
    /// idea's submitter with the planner's session label; returns whether it
    /// changed. A run that another run replaced changes nothing.
    async fn end_planning(
        &self,
        project: &ProjectAccess,
        (id, run_ms): (&IdeaId, u64),
        change: impl FnOnce(&Idea) -> Option<Idea> + Send,
        kind: EventKind,
        at_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let changed = if ledger.runs_since(id, run_ms).await? {
            ledger
                .find_idea(id)
                .await?
                .and_then(|stored| change(&stored))
        } else {
            None
        };
        if let Some(changed) = &changed {
            ledger.store_idea(changed, at_ms).await?;
            ledger
                .append_by(
                    Subject::project(),
                    kind,
                    (&changed.submitter, Some(idea::PLANNER_SESSION.to_owned())),
                    Some(id.as_str().to_owned()),
                    at_ms,
                )
                .await?;
        }
        ledger.commit().await?;

        Ok(changed.is_some())
    }

    /// Files what `seed` holds in `project`, which `transaction` inserted,
    /// commits it, and returns the project.
    async fn seed_project(
        transaction: Transaction<'static, Postgres>,
        project: Project,
        mut seed: Seed,
    ) -> Result<Project, SyncError> {
        let access = ProjectAccess {
            member: project.id.owner,
            project: project.id.clone(),
        };
        let mut ledger = Ledger::lock_in(transaction, &access).await?;
        if let Some(milestone) = seed.milestone.as_ref() {
            ledger.insert_milestone(milestone).await?;
        }
        ledger
            .file_repositories(seed.tasks.iter_mut(), false)
            .await?;
        for task in &seed.tasks {
            let number = ledger.insert_task(task).await?;
            if let Some(request) = &task.claim {
                ledger.grant(number, request, ClaimDecision::Fresh).await?;
            }
        }
        ledger.commit().await?;

        Ok(project)
    }
}

#[async_trait]
impl Store for PostgresStore {
    async fn create_project(&self, project: Project, seed: Seed) -> Result<Project, SyncError> {
        let mut transaction = self.pool.begin().await?;
        if !record::insert_project(&mut transaction, &project).await? {
            return Err(Refusal::ProjectExists.into());
        }

        Self::seed_project(transaction, project, seed).await
    }

    async fn create_project_in_quota(
        &self,
        project: Project,
        seed: Seed,
    ) -> Result<Project, SyncError> {
        let mut transaction = self.pool.begin().await?;
        invitation::lock_account(&mut transaction, project.created_by).await?;
        let holdings =
            record::holdings(&mut transaction, project.created_by, project.created_at_ms).await?;
        if !record::insert_project(&mut transaction, &project).await? {
            return Err(Refusal::ProjectExists.into());
        }
        project::check_quota(holdings, project.created_at_ms)?;

        Self::seed_project(transaction, project, seed).await
    }

    async fn list_projects(
        &self,
        member: u64,
        staleness: Staleness,
    ) -> Result<Vec<Listed>, SyncError> {
        let mut read = self.read().await?;
        let rows = sqlx::query(record::projects_joined!(
            "p.id, p.key, p.name, p.repositories, p.created_at_ms, p.owner_github_id, \
             p.created_by_github_id, p.agents_decide, (SELECT count(*) FROM tasks t WHERE \
             t.project_id = p.id AND t.status = 'done') AS done, (SELECT count(*) FROM tasks t \
             WHERE t.project_id = p.id AND t.status = 'canceled') AS canceled",
            " ORDER BY p.key, p.owner_github_id"
        ))
        .bind(record::bound(member))
        .fetch_all(&mut *read)
        .await?;
        let open = sqlx::query(entries!(
            "JOIN project_members m ON m.project_id = t.project_id AND m.github_id = $1 WHERE \
             t.status = 'open'"
        ))
        .bind(record::bound(member))
        .fetch_all(&mut *read)
        .await?;
        let mut milestones = record::joined_open_milestones(&mut read, member).await?;
        let agents_decide = rows
            .iter()
            .map(|row| {
                Ok((
                    record::column(row, "id")?,
                    record::column(row, "agents_decide")?,
                ))
            })
            .collect::<Result<HashMap<i64, bool>, SyncError>>()?;
        let mut counts: HashMap<i64, Counts> = HashMap::new();
        for row in &open {
            let project: i64 = record::column(row, "project_id")?;
            let entry = record::entry_of(row)?;
            counts.entry(project).or_default().count_entry(
                &entry,
                staleness,
                agents_decide.get(&project).copied().unwrap_or_default(),
            );
        }
        let mut projects = Vec::with_capacity(rows.len());
        for row in &rows {
            let id: i64 = record::column(row, "id")?;
            let done: i64 = record::column(row, "done")?;
            let canceled: i64 = record::column(row, "canceled")?;
            let mut project_counts = counts.remove(&id).unwrap_or_default();
            project_counts.add(TaskState::Done, done.cast_unsigned());
            project_counts.add(TaskState::Canceled, canceled.cast_unsigned());
            projects.push(Listed {
                counts: project_counts,
                open_milestones: milestones.remove(&id).unwrap_or_default(),
                project: record::project_of(row)?,
            });
        }

        Ok(projects)
    }

    async fn member_projects(&self, member: u64) -> Result<Vec<Project>, SyncError> {
        let mut connection = self.pool.acquire().await?;
        let rows = sqlx::query(record::projects_joined!(
            "p.key, p.name, p.repositories, p.created_at_ms, p.owner_github_id, \
             p.created_by_github_id, p.agents_decide",
            " ORDER BY p.key, p.owner_github_id"
        ))
        .bind(record::bound(member))
        .fetch_all(&mut *connection)
        .await?;

        rows.iter().map(record::project_of).collect()
    }

    async fn find_project(
        &self,
        member: u64,
        key: &ProjectKey,
    ) -> Result<Option<Project>, SyncError> {
        let mut connection = self.pool.acquire().await?;

        record::project_by_key(&mut connection, member, key).await
    }

    async fn overview(
        &self,
        project: &ProjectAccess,
        closed_limit: usize,
        event_limit: usize,
        staleness: Staleness,
    ) -> Result<Overview, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let mut open = record::open_entries(&mut read, stored.id).await?;
        record::attach_latest_links(&mut read, stored.id, &mut open).await?;
        let closed = sqlx::query(entries!(
            "WHERE t.project_id = $1 AND t.status <> 'open' ORDER BY t.closed_at_ms DESC, \
             t.number DESC LIMIT $2"
        ))
        .bind(stored.id)
        .bind(record::limit(closed_limit))
        .fetch_all(&mut *read)
        .await?;
        let events = record::latest_events(
            &mut read,
            events!("WHERE project_id = $1 ORDER BY seq DESC LIMIT $2"),
            stored.id,
            None,
            record::limit(event_limit),
        )
        .await?;
        let milestones = record::milestone_entries(&mut read, stored.id, &open, staleness).await?;
        let unmet = record::unmet(&mut read, stored.id, &open).await?;

        Ok(Overview {
            closed: closed
                .iter()
                .map(record::entry_of)
                .collect::<Result<_, _>>()?,
            events,
            latest_seq: stored.latest_seq,
            milestones,
            open,
            project: stored.project,
            unmet,
        })
    }

    async fn recent_spike_outcomes(
        &self,
        project: &ProjectAccess,
        limit: usize,
    ) -> Result<Vec<FinishedSpike>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;

        record::recent_spike_outcomes(&mut read, stored.id, limit).await
    }

    async fn status(
        &self,
        project: &ProjectAccess,
        limits: StatusLimits,
        staleness: Staleness,
    ) -> Result<Status, SyncError> {
        let mut snapshot = self.read().await?;
        let stored = record::existing_project(&mut snapshot, project).await?;
        let mut held = record::held_entries(&mut snapshot, stored.id).await?;
        record::attach_latest_links(&mut snapshot, stored.id, &mut held).await?;
        let unheld = record::unheld_counts(&mut snapshot, stored.id).await?;
        let milestones = record::milestones(&mut snapshot, stored.id).await?;
        let finished = record::finished_entries(&mut snapshot, stored.id, limits.finished).await?;
        let history = record::task_times(&mut snapshot, stored.id).await?;
        let done = record::done_lives(&mut snapshot, stored.id, staleness.now_ms).await?;
        let closed = record::closed_lives(&mut snapshot, stored.id, staleness.now_ms).await?;
        let blocked = record::blocked_entries(&mut snapshot, stored.id, limits.blocked).await?;
        let open_bugs: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM tasks WHERE project_id = $1 AND status = 'open' AND kind = 'bug'",
        )
        .bind(stored.id)
        .fetch_one(&mut *snapshot)
        .await?;
        let status_read = StatusRead {
            blocked,
            closed,
            done,
            finished,
            history,
            held,
            milestones,
            open_bugs: open_bugs.cast_unsigned(),
            project: stored.project,
            unheld,
        };

        Ok(Status::new(status_read, limits, staleness))
    }

    async fn roadmap(
        &self,
        project: &ProjectAccess,
        scope: RoadmapScope,
        done: Option<DoneWork>,
        limits: RoadmapLimits,
        staleness: Staleness,
    ) -> Result<RoadmapRead, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let filing = match scope {
            RoadmapScope::All => record::Filing::Any,
            RoadmapScope::Milestone(number) => {
                let (id, _) = record::milestone(&mut read, stored.id, number)
                    .await?
                    .ok_or(SyncError::Refused(Refusal::MilestoneNotFound(number)))?;

                record::Filing::Milestone(id)
            }
        };
        let count = record::open_count(&mut read, stored.id).await?;
        let (closed, unclaimed): (Vec<StateCount>, Vec<StateCount>) =
            record::unheld_counts(&mut read, stored.id)
                .await?
                .into_iter()
                .map(|(milestone, state, count)| StateCount {
                    count,
                    milestone,
                    state,
                })
                .partition(|counted| counted.state != TaskState::Unclaimed);
        let (open, dependencies) = if limits.overflows(count) {
            let held = record::held_entries(&mut read, stored.id).await?;
            let mut counted = unclaimed;
            counted.extend(roadmap::state_counts(&held, staleness));

            (OpenRead::Counted(counted), Vec::new())
        } else {
            let mut open = record::open_lines(&mut read, stored.id).await?;
            record::attach_latest_links(&mut read, stored.id, &mut open).await?;
            let dependencies = record::open_dependencies(&mut read, stored.id).await?;

            (
                OpenRead::Tasks(
                    open.iter()
                        .map(|entry| roadmap::open_task(entry, staleness))
                        .collect(),
                ),
                dependencies,
            )
        };
        let milestones = record::milestones(&mut read, stored.id).await?;
        let mut roadmap = RoadmapRead {
            closed,
            dependencies,
            done: Vec::new(),
            milestones: milestones.iter().map(roadmap::lane_milestone).collect(),
            open,
            project: stored.project.to_api(),
        };
        if roadmap.shows_done(scope, done) {
            let finished = record::finished_in(&mut read, stored.id, filing, limits.tasks).await?;
            let numbers: Vec<u64> = finished.iter().map(|entry| entry.task.number).collect();
            let mut declared =
                record::declared_dependencies(&mut read, stored.id, &numbers).await?;
            roadmap.done = finished
                .iter()
                .map(|entry| {
                    roadmap::done_task(
                        entry,
                        declared.remove(&entry.task.number).unwrap_or_default(),
                    )
                })
                .collect();
        }

        Ok(roadmap)
    }

    async fn task(
        &self,
        project: &ProjectAccess,
        number: u64,
        event_limit: Option<usize>,
    ) -> Result<TaskView, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let entry = record::entry(&mut read, stored.id, number)
            .await?
            .ok_or(SyncError::Refused(Refusal::TaskNotFound(number)))?;
        let milestone = record::milestone(&mut read, stored.id, entry.task.milestone)
            .await?
            .map(|(_, milestone)| milestone)
            .ok_or(SyncError::Refused(Refusal::MilestoneNotFound(
                entry.task.milestone,
            )))?;
        let follows_up = match entry.task.follows_up {
            Some(followed) => record::entry(&mut read, stored.id, followed).await?,
            None => None,
        };
        let (follow_ups, more_follow_ups) =
            record::follow_ups(&mut read, stored.id, number, TASK_FOLLOW_UPS).await?;
        let events = record::latest_events(
            &mut read,
            events!("WHERE project_id = $1 AND task_number = $2 ORDER BY seq DESC LIMIT $3"),
            stored.id,
            Some(number),
            event_limit.map_or(i64::MAX, record::limit),
        )
        .await?;
        let marks = record::timing_marks(&mut read, stored.id, number).await?;
        let depends_on = record::dependencies(&mut read, stored.id, number).await?;
        let links = record::links(&mut read, stored.id, number).await?;
        let dependencies = record::dependency_entries(&mut read, stored.id, number).await?;
        let (dependents, more_dependents) =
            record::dependents(&mut read, stored.id, number, TASK_DEPENDENTS).await?;
        let listed: Vec<TaskEntry> = dependencies.iter().chain(&dependents).cloned().collect();
        let unmet = record::unmet(&mut read, stored.id, &listed).await?;

        Ok(TaskView {
            dependencies,
            dependents,
            depends_on,
            entry,
            events,
            follow_ups,
            follows_up,
            links,
            marks,
            milestone,
            more_dependents,
            more_follow_ups,
            unmet,
        })
    }

    async fn search(
        &self,
        project: &ProjectAccess,
        query: &SearchQuery,
    ) -> Result<Searched, SyncError> {
        /// A task's number, status, title, brief, summary, kind, and
        /// repository.
        type Row = (
            i64,
            String,
            String,
            String,
            Option<String>,
            String,
            Option<String>,
        );
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT number, status, title, brief, summary, kind, repository FROM tasks WHERE \
             project_id = $1",
        )
        .bind(stored.id)
        .fetch_all(&mut *read)
        .await?;
        let vectors: HashMap<u64, Vec<f32>> = match &query.semantic {
            Some(semantic) => {
                let rows: Vec<(i64, Vec<f32>)> = sqlx::query_as(
                    "SELECT number, embedding::real[] FROM tasks WHERE project_id = $1 AND \
                     embedding_model = $2 AND embedding IS NOT NULL",
                )
                .bind(stored.id)
                .bind(semantic.model.as_str())
                .fetch_all(&mut *read)
                .await?;
                rows.into_iter()
                    .map(|(number, vector)| (number.cast_unsigned(), vector))
                    .collect()
            }
            None => HashMap::new(),
        };
        let mut texts = Vec::with_capacity(rows.len());
        for (number, status, title, brief, summary, kind, repository) in &rows {
            texts.push(Searchable {
                brief,
                kind: record::kind_from(kind)?,
                number: number.cast_unsigned(),
                repository: repository.as_deref(),
                status: record::status_of(status)?,
                summary: summary.as_deref(),
                title,
                vector: vectors.get(&number.cast_unsigned()).map(Vec::as_slice),
            });
        }
        let ranking = query.rank(texts);
        let numbers: Vec<u64> = ranking.matches.iter().map(|found| found.number).collect();
        let entries = record::entries_in_order(&mut read, stored.id, &numbers).await?;

        Ok(Searched::of(ranking, entries))
    }

    async fn open_embeddings(
        &self,
        project: &ProjectAccess,
        model: &str,
    ) -> Result<Vec<Embedded>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let rows: Vec<(i64, String, Vec<f32>)> = sqlx::query_as(
            "SELECT number, title, embedding::real[] FROM tasks WHERE project_id = $1 AND status \
             = 'open' AND embedding_model = $2 AND embedding IS NOT NULL ORDER BY number",
        )
        .bind(stored.id)
        .bind(model)
        .fetch_all(&mut *read)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(number, title, vector)| Embedded {
                number: number.cast_unsigned(),
                title,
                vector,
            })
            .collect())
    }

    async fn finished_spikes(
        &self,
        project: &ProjectAccess,
        model: Option<&str>,
    ) -> Result<Vec<Finished>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let rows: Vec<(i64, String, String, Option<String>, Option<Vec<f32>>)> = sqlx::query_as(
            "SELECT number, title, spike_outcome, summary, CASE WHEN embedding_model = $2 THEN \
             embedding::real[] END FROM tasks WHERE project_id = $1 AND kind = 'spike' AND status \
             = 'done' AND spike_outcome IS NOT NULL ORDER BY number",
        )
        .bind(stored.id)
        .bind(model)
        .fetch_all(&mut *read)
        .await?;

        rows.into_iter()
            .map(|(number, title, outcome, summary, vector)| {
                Ok(Finished {
                    basis: Basis::Spike {
                        findings: summary.unwrap_or_default(),
                        outcome: SpikeOutcome::parse(&outcome).ok_or_else(failure::undecodable)?,
                    },
                    number: number.cast_unsigned(),
                    title,
                    vector,
                })
            })
            .collect()
    }

    async fn review_found(
        &self,
        project: &ProjectAccess,
        model: Option<&str>,
    ) -> Result<ReviewFound, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let rows: Vec<(
            i64,
            String,
            String,
            Option<String>,
            String,
            Option<String>,
            Option<Vec<f32>>,
        )> = sqlx::query_as(
            "SELECT t.number, t.title, t.status, t.summary, r.review_lens, (SELECT f.severity \
             FROM review_findings f WHERE f.project_id = t.project_id AND f.task_number = \
             t.number ORDER BY f.record_id DESC LIMIT 1), CASE WHEN t.embedding_model = $2 THEN \
             t.embedding::real[] END FROM tasks t JOIN tasks r ON r.project_id = t.project_id AND \
             r.number = t.follows_up AND r.kind = 'review' WHERE t.project_id = $1 ORDER BY \
             t.number",
        )
        .bind(stored.id)
        .bind(model)
        .fetch_all(&mut *read)
        .await?;
        let reviews: Vec<i64> = sqlx::query_scalar(
            "SELECT number FROM tasks WHERE project_id = $1 AND kind = 'review'",
        )
        .bind(stored.id)
        .fetch_all(&mut *read)
        .await?;

        Ok(ReviewFound {
            found: rows
                .into_iter()
                .map(|(number, title, status, summary, lens, severity, vector)| {
                    let severity = severity.as_deref().map(record::severity_of).transpose()?;

                    Ok(Filed {
                        lens: Lens::parse(&lens).ok_or_else(failure::undecodable)?,
                        number: number.cast_unsigned(),
                        severity,
                        status: record::status_of(&status)?,
                        summary: summary.unwrap_or_default(),
                        title,
                        vector,
                    })
                })
                .collect::<Result<_, SyncError>>()?,
            reviews: reviews.into_iter().map(i64::cast_unsigned).collect(),
        })
    }

    async fn pending_embeddings(
        &self,
        model: &str,
        after: Option<&Position>,
        limit: usize,
    ) -> Result<Vec<Pending>, SyncError> {
        let rows: Vec<(
            i64,
            String,
            i64,
            String,
            String,
            Option<String>,
            Vec<String>,
        )> = sqlx::query_as(
            "SELECT t.created_at_ms, p.key, t.number, t.title, t.brief, t.summary, \
             t.acceptance_criteria FROM tasks t JOIN projects p ON p.id = t.project_id WHERE \
             (t.embedding IS NULL OR t.embedding_model <> $1) AND ($2::BIGINT IS NULL OR \
             (t.created_at_ms, p.key, t.number) > ($2, $3, $4)) ORDER BY t.created_at_ms, p.key, \
             t.number LIMIT $5",
        )
        .bind(model)
        .bind(after.map(|after| record::bound(after.created_at_ms)))
        .bind(after.map(|after| after.project.as_str()))
        .bind(after.map(|after| record::bound(after.number)))
        .bind(record::limit(limit))
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(created_at_ms, project, number, title, brief, summary, acceptance_criteria)| {
                    Pending {
                        position: Position {
                            created_at_ms: created_at_ms.cast_unsigned(),
                            number: number.cast_unsigned(),
                            project,
                        },
                        source: Source {
                            acceptance_criteria,
                            brief,
                            summary,
                            title,
                        },
                    }
                },
            )
            .collect())
    }

    async fn store_embedding(
        &self,
        pending: &Pending,
        model: &str,
        vector: &[f32],
    ) -> Result<bool, SyncError> {
        let stored = sqlx::query(
            "UPDATE tasks SET embedding = $3::REAL[]::vector, embedding_model = $4 WHERE \
             project_id = (SELECT id FROM projects WHERE key = $1) AND number = $2 AND title = $5 \
             AND brief = $6 AND summary IS NOT DISTINCT FROM $7 AND acceptance_criteria = $8",
        )
        .bind(pending.position.project.as_str())
        .bind(record::bound(pending.position.number))
        .bind(vector)
        .bind(model)
        .bind(pending.source.title.as_str())
        .bind(pending.source.brief.as_str())
        .bind(pending.source.summary.as_deref())
        .bind(&pending.source.acceptance_criteria)
        .execute(&self.pool)
        .await?;

        Ok(stored.rows_affected() == 1)
    }

    async fn changes(
        &self,
        project: &ProjectAccess,
        after: u64,
        limit: usize,
    ) -> Result<Changes, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let rows = sqlx::query(events!(
            "WHERE project_id = $1 AND seq > $2 ORDER BY seq LIMIT $3"
        ))
        .bind(stored.id)
        .bind(record::bound(after))
        .bind(record::limit(limit))
        .fetch_all(&mut *read)
        .await?;

        Ok(Changes {
            events: rows.iter().map(record::event).collect::<Result<_, _>>()?,
            latest_seq: stored.latest_seq,
        })
    }

    async fn create_task(
        &self,
        project: &ProjectAccess,
        mut task: NewTask,
    ) -> Result<Costed<TaskEntry>, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        if let Some(request) = task.claim.take() {
            task.claim = Some(ledger.checked_worker(request).await?);
        }
        ledger.file_repositories([&mut task], false).await?;
        let number = task.draft.milestone;
        let found = ledger.find_milestone(number).await?;
        milestone::check_filing(number, found.as_ref())?;
        let mut reports = None;
        if let Some(follows_up) = task.follows_up {
            let found = ledger.find_entry(follows_up).await?;
            task::check_follow_up(follows_up, found.as_ref(), &task.creator, task.staleness)?;
            reports = repair::reported(task.kind.kind, found.as_ref());
        }
        let statuses = ledger.statuses(&task.depends_on).await?;
        let next_number = ledger.next_number();
        let depends_on = dependency::plan_new(next_number, &task.depends_on, |other| {
            statuses.get(&other).copied()
        })?;
        let mut costs = Vec::new();
        if !depends_on.is_empty() {
            let (before, checkpoints) = ledger.open_graph().await?;
            let after = checkpoint::with_created(&before, [(next_number, depends_on.as_slice())]);
            checkpoint::check_horizon(
                &before,
                &after,
                |number| {
                    number == next_number && task.kind.kind == TaskKind::Checkpoint
                        || checkpoints.contains(&number)
                },
                "depends_on",
                |_| None,
            )?;
            costs = dependency::costs(&before, &after);
        }
        if let Some(not_duplicates) = &task.guard {
            ledger.guard(&task, not_duplicates, reports).await?;
        }
        if let Some(request) = &task.claim {
            claim::check_settled(&ledger.held_entries().await?, request, None, None)?;
        }
        let number = ledger.insert_task(&task).await?;
        for other in depends_on {
            ledger
                .insert_dependency(number, other, task.staleness.now_ms)
                .await?;
        }
        if let Some(request) = &task.claim {
            ledger.grant(number, request, ClaimDecision::Fresh).await?;
        }
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(Costed {
            costs,
            value: entry,
        })
    }

    async fn create_tasks(
        &self,
        project: &ProjectAccess,
        mut tasks: Vec<PlannedTask>,
    ) -> Result<Costed<Vec<TaskEntry>>, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let entries = ledger.insert_planned(&mut tasks).await?;
        ledger.commit().await?;

        Ok(entries)
    }

    async fn set_task_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        milestone: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        if ledger.entry(number).await?.task.milestone != milestone {
            let found = ledger.find_milestone(milestone).await?;
            milestone::check_filing(milestone, found.as_ref())?;
            ledger.store_task_milestone(number, milestone).await?;
            ledger
                .append(
                    Subject::task_in(number, milestone),
                    EventKind::TaskMilestoneSet,
                    actor,
                    None,
                    None,
                    at_ms,
                )
                .await?;
        }
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(entry)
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
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let task = ledger.entry(number).await?.task;
        let current = ledger.dependencies(number).await?;
        let statuses = ledger.statuses(&change.add).await?;
        let planned = dependency::plan(&task, &current, &change, |other| {
            statuses.get(&other).copied()
        })?;
        let edges = ledger.open_edges_from(&planned.added_open).await?;
        // The read holds only dependencies whose task is open.
        dependency::check_cycle(number, &planned, &edges, |_| true)?;
        let mut costs = Vec::new();
        if !planned.added_open.is_empty() {
            let (before, checkpoints) = ledger.open_graph().await?;
            checkpoint::check_change(&before, number, &planned, |other| {
                checkpoints.contains(&other)
            })?;
            costs = dependency::costs(&before, &before.with_change(number, &planned));
        }
        for removed in planned.removed {
            ledger.delete_dependency(number, removed).await?;
            ledger
                .append(
                    Subject::task(number),
                    EventKind::TaskDependencyRemoved,
                    actor,
                    session.clone(),
                    Some(dependency::event_body(removed)),
                    at_ms,
                )
                .await?;
        }
        for added in planned.added {
            ledger.insert_dependency(number, added, at_ms).await?;
            ledger
                .append(
                    Subject::task(number),
                    EventKind::TaskDependencyAdded,
                    actor,
                    session.clone(),
                    Some(dependency::event_body(added)),
                    at_ms,
                )
                .await?;
        }
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(Costed {
            costs,
            value: entry,
        })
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
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let task = ledger.entry(number).await?.task;
        let current = ledger.links(number).await?;
        let planned = link::plan(&task, &current, &change)?;
        for removed in &planned.removed {
            ledger.delete_link(number, removed).await?;
            ledger
                .append(
                    Subject::task(number),
                    EventKind::TaskLinkRemoved,
                    actor,
                    session.clone(),
                    Some(removed.clone()),
                    at_ms,
                )
                .await?;
        }
        for relabeled in &planned.relabeled {
            ledger.relabel_link(number, relabeled).await?;
            ledger
                .append(
                    Subject::task(number),
                    EventKind::TaskLinkAdded,
                    actor,
                    session.clone(),
                    Some(link::event_body(relabeled)),
                    at_ms,
                )
                .await?;
        }
        for added in &planned.added {
            let seq = ledger
                .append(
                    Subject::task(number),
                    EventKind::TaskLinkAdded,
                    actor,
                    session.clone(),
                    Some(link::event_body(added)),
                    at_ms,
                )
                .await?;
            ledger.insert_link(number, added, seq, 0).await?;
        }
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(entry)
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
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let entry = ledger.entry(number).await?;
        let task = entry.task.clone();
        let change = request
            .decide(
                number,
                Current {
                    acceptance_criteria: &task.acceptance_criteria,
                    brief: &task.brief,
                    human_input: task.human_input.as_ref(),
                    human_input_recorded: task.human_input_recorded.as_ref(),
                    spike: task.spike.as_ref(),
                    title: &task.title,
                },
                task.status == TaskStatus::Open,
                at_ms,
            )
            .map_err(Refusal::Invalid)?;
        let mut withdrawn = None;
        if let Some(change) = change {
            if let Some(spike) = &change.spike {
                task::check_spike_editor(&entry, actor)?;
                ledger.set_spike(number, spike).await?;
            }
            if change.title != task.title || change.brief != task.brief {
                ledger
                    .set_text(number, &change.title, &change.brief)
                    .await?;
            }
            if change.acceptance_criteria != task.acceptance_criteria {
                ledger
                    .set_criteria(number, &change.acceptance_criteria)
                    .await?;
            }
            if let Some(body) = change.body {
                ledger
                    .append(
                        Subject::task(number),
                        EventKind::TaskEdited,
                        actor,
                        session.clone(),
                        Some(body),
                        at_ms,
                    )
                    .await?;
            }
            if let Some(set) = change.human_input {
                let changed_seq = ledger
                    .append(
                        Subject::task(number),
                        EventKind::TaskHumanInputSet,
                        actor,
                        session.clone(),
                        Some(set.body),
                        at_ms,
                    )
                    .await?;
                if !stays_settled(
                    task.human_input_recorded.as_ref(),
                    task.human_input.as_ref(),
                    &set.forecast,
                ) {
                    // First, since the table refuses a decision that settles a
                    // forecast it may not.
                    ledger.end_settling(number, changed_seq).await?;
                }
                ledger.set_human_input(number, &set.forecast).await?;
                let mut recorded = task.human_input_recorded.as_ref();
                withdrawn = outdated(recorded, &set.forecast);
                if let Some(topic) = withdrawn {
                    ledger
                        .withdraw_answer(number, topic, (actor, session), at_ms)
                        .await?;
                    recorded = None;
                }
                ledger
                    .answer_from_decision(number, (Some(&set.forecast), recorded), at_ms)
                    .await?;
            }
        }
        let passed = ledger.note_time_box(number, actor, at_ms).await?;
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(Edited {
            entry,
            passed,
            withdrawn,
        })
    }

    async fn record_human_input(
        &self,
        project: &ProjectAccess,
        number: u64,
        text: &str,
        actor: &Account,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        task::check_takes_input(&ledger.entry(number).await?.task)?;
        let text = human_input::answer(text).map_err(Refusal::Invalid)?;
        let seq = ledger
            .append(
                Subject::task(number),
                EventKind::HumanInputRecorded,
                actor,
                None,
                Some(text.clone()),
                at_ms,
            )
            .await?;
        ledger.end_settling(number, seq).await?;
        ledger
            .set_recorded_input(
                number,
                &HumanInputRecorded {
                    at_ms,
                    by: actor.github_login.clone(),
                    text,
                    topic: None,
                },
            )
            .await?;
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(entry)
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
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let task = ledger.entry(number).await?.task;
        let listed = ledger.project().await?.repositories;
        let named = repository::named(&listed, requested)?;
        if task.repository.as_deref() != Some(named.as_str()) {
            ledger
                .name_repository(
                    number,
                    (&named, task.repository.as_deref()),
                    actor,
                    session,
                    at_ms,
                )
                .await?;
        }
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(entry)
    }

    async fn change_repositories(
        &self,
        project: &ProjectAccess,
        (add, remove): (&[String], &[String]),
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Project, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let mut stored = ledger.project().await?;
        let open = ledger.open_repositories().await?;
        let change = repository::plan(ledger.role(), &stored.repositories, (add, remove), &open)?;
        if !change.is_empty() {
            stored.repositories = change.apply(&stored.repositories);
            ledger.store_repositories(&stored.repositories).await?;
        }
        let events = change
            .removed
            .into_iter()
            .map(|name| (EventKind::ProjectRepositoryRemoved, name))
            .chain(
                change
                    .added
                    .into_iter()
                    .map(|name| (EventKind::ProjectRepositoryAdded, name)),
            );
        for (kind, name) in events {
            ledger
                .append(
                    Subject::project(),
                    kind,
                    actor,
                    session.clone(),
                    Some(name),
                    at_ms,
                )
                .await?;
        }
        ledger.commit().await?;

        Ok(stored)
    }

    async fn decisions(&self, project: &ProjectAccess) -> Result<Vec<StandingDecision>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let rows = sqlx::query(concat!(
            "SELECT ",
            decision_columns!(),
            " FROM standing_decisions WHERE project_id = $1"
        ))
        .bind(stored.id)
        .fetch_all(&mut *read)
        .await?;
        let mut decisions = rows
            .iter()
            .map(decision_of)
            .collect::<Result<Vec<_>, _>>()?;
        sort(&mut decisions);

        Ok(decisions)
    }

    async fn set_decision(
        &self,
        project: &ProjectAccess,
        (topic, text): (Topic, &str),
        actor: &Account,
        at_ms: u64,
    ) -> Result<StandingDecision, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let current = ledger.decision(topic).await?;
        let set = decision::set(
            ledger.role(),
            (topic, text),
            current.as_ref(),
            (actor, at_ms),
        )?;
        if let Some(body) = set.body {
            ledger.store_decision(&set.decision).await?;
            ledger
                .append(
                    Subject::project(),
                    EventKind::DecisionSet,
                    actor,
                    None,
                    Some(body),
                    at_ms,
                )
                .await?;
            ledger.answer_open_tasks(&set.decision, at_ms).await?;
        }
        ledger.commit().await?;

        Ok(set.decision)
    }

    async fn revoke_decision(
        &self,
        project: &ProjectAccess,
        topic: Topic,
        actor: &Account,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let current = ledger.decision(topic).await?;
        let body = decision::revoke(ledger.role(), topic, current.as_ref())?;
        if let Some(body) = body {
            ledger.delete_decision(topic).await?;
            ledger
                .append(
                    Subject::project(),
                    EventKind::DecisionRevoked,
                    actor,
                    None,
                    Some(body),
                    at_ms,
                )
                .await?;
            ledger
                .withdraw_decision_answers(topic, actor, at_ms)
                .await?;
        }
        ledger.commit().await?;

        Ok(())
    }

    async fn set_agents_decide(
        &self,
        project: &ProjectAccess,
        on: bool,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Project, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let mut stored = ledger.project().await?;
        let body = decision_record::agents_decide(ledger.role(), stored.agents_decide, on)?;
        if let Some(body) = body {
            stored.agents_decide = on;
            let (connection, id) = ledger.connection();
            decided::set_agents_decide(connection, id, on).await?;
            ledger
                .append(
                    Subject::project(),
                    EventKind::AgentsDecideSet,
                    actor,
                    None,
                    Some(body.to_owned()),
                    at_ms,
                )
                .await?;
        }
        ledger.commit().await?;

        Ok(stored)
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
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let session = ledger.proven_session(number, &proof).await?;
        let task = ledger.entry(number).await?.task;
        let agents_decide = ledger.project().await?.agents_decide;
        let settles = decision.settles_forecast();
        let planned = decision_record::agent(decision, &task, agents_decide)?;
        ledger.touch_claim(number, at_ms).await?;
        let record = ledger
            .keep_decision(
                (Subject::task(number), EventKind::DecisionRecorded),
                planned,
                (actor, session),
                at_ms,
            )
            .await?;
        if settles {
            ledger.end_settling(number, record.seq).await?;
            let (connection, id) = ledger.connection();
            decided::settle(connection, id, number, Some(record.seq)).await?;
        }
        ledger.commit().await?;

        Ok(record)
    }

    async fn decision_records(
        &self,
        project: &ProjectAccess,
        query: DecisionQuery,
    ) -> Result<Vec<DecisionRecord>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;

        decided::list(&mut read, stored.id, query).await
    }

    async fn recent_agent_decisions(
        &self,
        project: &ProjectAccess,
        query: RecentQuery<'_>,
    ) -> Result<RecentDecisions, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;

        decided::recent(&mut read, stored.id, query).await
    }

    async fn set_rule(
        &self,
        project: &ProjectAccess,
        draft: RuleDraft,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let (connection, id) = ledger.connection();
        let mut named = [None, None];
        for (found, seq) in named.iter_mut().zip([draft.source, draft.replaces]) {
            if let Some(seq) = seq {
                *found = decided::find(connection, id, seq).await?;
            }
        }
        let [source, replaced] = named;
        let kept = Kept {
            live_rules: decided::live_rules(connection, id).await?,
            replaced: replaced.as_ref(),
            source: source.as_ref(),
        };
        let planned = decision_record::rule(ledger.role(), &draft, kept)?;
        let record = ledger
            .keep_decision(
                (Subject::project(), EventKind::RuleSet),
                planned,
                (actor, None),
                at_ms,
            )
            .await?;
        if let Some(replaced) = draft.replaces {
            let (connection, id) = ledger.connection();
            decided::end(connection, id, replaced, record.seq).await?;
        }
        ledger.commit().await?;

        Ok(record)
    }

    async fn revoke_rule(
        &self,
        project: &ProjectAccess,
        seq: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let (connection, id) = ledger.connection();
        let found = decided::find(connection, id, seq).await?;
        let rule = decision_record::revoke(ledger.role(), found.as_ref())?.clone();
        let ended_seq = ledger
            .append(
                Subject::project(),
                EventKind::RuleRevoked,
                actor,
                None,
                Some(rule.question.clone()),
                at_ms,
            )
            .await?;
        let (connection, id) = ledger.connection();
        decided::end(connection, id, seq, ended_seq).await?;
        ledger.commit().await?;

        Ok(DecisionRecord {
            ended_seq: Some(ended_seq),
            ..rule
        })
    }

    async fn pending_decision_embeddings(
        &self,
        model: &str,
        after: Option<&Position>,
        limit: usize,
    ) -> Result<Vec<PendingDecision>, SyncError> {
        decided::pending(&self.pool, model, after, limit).await
    }

    async fn store_decision_embedding(
        &self,
        pending: &PendingDecision,
        model: &str,
        vector: &[f32],
    ) -> Result<bool, SyncError> {
        decided::embed(&self.pool, &pending.position, (model, vector)).await
    }

    async fn earlier_decisions(
        &self,
        project: &ProjectAccess,
        query: EarlierQuery<'_>,
    ) -> Result<Vec<Compared>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;

        decided::earlier(&mut read, stored.id, query).await
    }

    async fn review_schedules(
        &self,
        project: &ProjectAccess,
    ) -> Result<Vec<ReviewSchedule>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;

        record::review_schedules(&mut read, stored.id).await
    }

    async fn set_review_schedule(
        &self,
        project: &ProjectAccess,
        schedule: &Schedule,
        actor: &Account,
        at_ms: u64,
    ) -> Result<ReviewSchedule, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let current = ledger.review_schedule(schedule.lens).await?;
        let home = ledger.find_milestone(schedule.milestone).await?;
        let set = review::set(
            ledger.role(),
            (schedule, home.as_ref()),
            current.as_ref(),
            (actor, at_ms),
        )?;
        if let Some(body) = set.body {
            ledger.store_review_schedule(&set.schedule).await?;
            ledger
                .append(
                    Subject::milestone(set.schedule.schedule.milestone),
                    EventKind::ReviewScheduleSet,
                    actor,
                    None,
                    Some(body),
                    at_ms,
                )
                .await?;
        }
        ledger.commit().await?;

        Ok(set.schedule)
    }

    async fn remove_review_schedule(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        actor: &Account,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let current = ledger.review_schedule(lens).await?;
        let removal = review::remove(ledger.role(), current.as_ref())?;
        if let Some(removal) = removal {
            ledger.delete_review_schedule(lens).await?;
            ledger
                .append(
                    Subject::milestone(removal.milestone),
                    EventKind::ReviewScheduleRemoved,
                    actor,
                    None,
                    Some(removal.body),
                    at_ms,
                )
                .await?;
        }
        ledger.commit().await?;

        Ok(())
    }

    async fn apply_review_preset(
        &self,
        project: &ProjectAccess,
        milestone: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Vec<ReviewSchedule>, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let current = ledger.review_schedules().await?;
        let home = ledger.find_milestone(milestone).await?;
        let added = review::apply_preset(
            ledger.role(),
            (milestone, home.as_ref()),
            &current,
            (actor, at_ms),
        )?;
        for kept in &added {
            ledger.store_review_schedule(kept).await?;
            ledger
                .append(
                    Subject::milestone(milestone),
                    EventKind::ReviewScheduleSet,
                    actor,
                    None,
                    Some(kept.schedule.lens.as_str().to_owned()),
                    at_ms,
                )
                .await?;
        }
        let kept = ledger.review_schedules().await?;
        ledger.commit().await?;

        Ok(kept)
    }

    async fn review_records(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        limit: usize,
    ) -> Result<Vec<ReviewRecord>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;

        record::review_records(&mut read, stored.id, lens, record::limit(limit)).await
    }

    async fn review_standing(&self, project: &ProjectAccess) -> Result<Vec<Standing>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let open = record::open_review_tasks(&mut read, stored.id).await?;

        Ok(record::latest_review_records(&mut read, stored.id)
            .await?
            .into_iter()
            .map(|latest| Standing {
                lens: latest.lens,
                open: open
                    .iter()
                    .filter(|(lens, _)| *lens == latest.lens)
                    .map(|(_, task)| *task)
                    .collect(),
                latest,
            })
            .collect())
    }

    async fn due_reviews(&self, now_ms: u64, limit: usize) -> Result<Vec<Due>, SyncError> {
        let mut read = self.read().await?;
        let rows: Vec<(i64, String, i64, String)> = sqlx::query_as(
            "SELECT p.id, p.key, p.owner_github_id, rs.lens FROM review_schedules rs JOIN \
             projects p ON p.id = rs.project_id WHERE rs.enabled AND (rs.next_due_at_ms IS NULL \
             OR rs.next_due_at_ms <= $1) ORDER BY rs.next_due_at_ms NULLS FIRST, p.key, rs.lens \
             LIMIT $2",
        )
        .bind(record::bound(now_ms))
        .bind(record::limit(limit))
        .fetch_all(&mut *read)
        .await?;
        let mut due = Vec::with_capacity(rows.len());
        for (id, key, owner, lens) in rows {
            let lens = Lens::parse(&lens).ok_or_else(failure::undecodable)?;
            let kept = record::review_schedule(&mut read, id, lens)
                .await?
                .ok_or_else(failure::undecodable)?;
            due.push(Due {
                last: record::last_review(&mut read, id, lens).await?,
                project: ProjectId {
                    key: ProjectKey::parse(&key)
                        .ok()
                        .ok_or_else(failure::undecodable)?,
                    owner: owner.cast_unsigned(),
                },
                schedule: kept.schedule,
            });
        }

        Ok(due)
    }

    async fn file_due_review(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        request: &Request,
        now_ms: u64,
    ) -> Result<Outcome, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let current = ledger.review_schedule(lens).await?;
        let open_review = ledger.open_review(lens).await?.is_some();
        let home = match &current {
            Some(kept) => ledger.find_milestone(kept.schedule.milestone).await?,
            None => None,
        };
        if let Some(skipped) = review::skip(current.as_ref(), open_review, home.as_ref(), now_ms) {
            if skipped != Outcome::NotDue
                && let Some(kept) = &current
            {
                if let (Outcome::Computed, Some(board)) = (&skipped, &request.board) {
                    ledger
                        .insert_review_record(&ReviewRecord::of_board(board.clone(), now_ms))
                        .await?;
                }
                ledger
                    .store_review_schedule(&review::advance(kept, now_ms))
                    .await?;
            }
            ledger.commit().await?;

            return Ok(skipped);
        }
        let kept = current.ok_or(Refusal::ProjectNotFound)?;
        let task = review::new_task((&kept, project.project.owner), request, now_ms)?;
        let number = ledger.insert_task(&task).await?;
        ledger
            .store_review_schedule(&review::advance(&kept, now_ms))
            .await?;
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(Outcome::Filed(Box::new(entry)))
    }

    async fn lens_review(
        &self,
        project: &ProjectAccess,
        lens: Lens,
    ) -> Result<Option<Due>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let Some(kept) = record::review_schedule(&mut read, stored.id, lens).await? else {
            return Ok(None);
        };

        Ok(Some(Due {
            last: record::last_review(&mut read, stored.id, lens).await?,
            project: project.project.clone(),
            schedule: kept.schedule,
        }))
    }

    async fn file_requested_review(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        requester: &Requester,
        request: &Request,
        now_ms: u64,
    ) -> Result<Requested, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let current = ledger.review_schedule(lens).await?;
        let open_review = ledger.open_review(lens).await?;
        let home = match &current {
            Some(kept) => ledger.find_milestone(kept.schedule.milestone).await?,
            None => None,
        };
        if let Some(open) = review::check_request(
            lens,
            current.as_ref().map(|kept| &kept.schedule),
            open_review,
            home.as_ref(),
        )? {
            return Ok(open);
        }
        let kept = current.ok_or(Refusal::ProjectNotFound)?;
        let task =
            review::new_requested_task((&kept, project.project.owner), requester, request, now_ms)?;
        let number = ledger.insert_task(&task).await?;
        ledger
            .store_review_schedule(&review::advance(&kept, now_ms))
            .await?;
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(Requested::Filed(Box::new(entry)))
    }

    async fn submit_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        text: &str,
        submitter: &Account,
        at_ms: u64,
    ) -> Result<Idea, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let (from_ms, to_ms) = idea::day_of(at_ms);
        let taken = ledger.ideas_between(from_ms, to_ms).await?;
        let stored = idea::submit((id, &project.project.key), text, taken, (submitter, at_ms))?;
        ledger.insert_idea(&stored).await?;
        ledger
            .append(
                Subject::project(),
                EventKind::IdeaSubmitted,
                submitter,
                None,
                Some(id.as_str().to_owned()),
                at_ms,
            )
            .await?;
        ledger.commit().await?;

        Ok(idea::answer(stored))
    }

    async fn take_idea(&self, at_ms: u64) -> Result<Option<TakenIdea>, SyncError> {
        loop {
            let waiting = sqlx::query(
                "SELECT p.key, p.owner_github_id FROM ideas i JOIN projects p ON p.id = \
                 i.project_id WHERE i.state = 'submitted' ORDER BY i.submitted_at_ms, p.key, i.id \
                 LIMIT 1",
            )
            .fetch_optional(&self.pool)
            .await?;
            let Some(row) = waiting else {
                return Ok(None);
            };
            let key: String = record::column(&row, "key")?;
            let owner: i64 = record::column(&row, "owner_github_id")?;
            let project = ProjectId {
                key: ProjectKey::parse(&key)
                    .ok()
                    .ok_or_else(failure::undecodable)?,
                owner: owner.cast_unsigned(),
            };
            let mut ledger = Ledger::lock(
                &self.pool,
                &ProjectAccess {
                    member: project.owner,
                    project: project.clone(),
                },
            )
            .await?;
            let taken = ledger
                .next_idea()
                .await?
                .and_then(|waiting| idea::begin_planning(&waiting));
            if let Some(taken) = &taken {
                ledger.store_idea(taken, at_ms).await?;
                ledger.count_run(&taken.id).await?;
            }
            ledger.commit().await?;
            if let Some(taken) = taken {
                return Ok(Some(TakenIdea {
                    idea: idea::answer(taken),
                    project,
                }));
            }
        }
    }

    async fn recover_ideas(&self, now_ms: u64, lease_ms: u64) -> Result<Recovered, SyncError> {
        let due_ms = record::bound(now_ms) - record::bound(lease_ms);
        let mut recovered = Recovered::default();
        loop {
            let lapsed = sqlx::query(
                "SELECT p.key, p.owner_github_id FROM ideas i JOIN projects p ON p.id = \
                 i.project_id WHERE i.state = 'planning' AND i.updated_at_ms <= $1 ORDER BY \
                 i.updated_at_ms, p.key, i.id LIMIT 1",
            )
            .bind(due_ms)
            .fetch_optional(&self.pool)
            .await?;
            let Some(row) = lapsed else {
                break;
            };
            let key: String = record::column(&row, "key")?;
            let owner: i64 = record::column(&row, "owner_github_id")?;
            let project = ProjectId {
                key: ProjectKey::parse(&key)
                    .ok()
                    .ok_or_else(failure::undecodable)?,
                owner: owner.cast_unsigned(),
            };
            let mut ledger = Ledger::lock(
                &self.pool,
                &ProjectAccess {
                    member: project.owner,
                    project,
                },
            )
            .await?;
            let recovery = ledger
                .lapsed_idea(due_ms)
                .await?
                .and_then(|(lapsed, runs)| idea::recover(&lapsed, runs));
            match &recovery {
                Some(Recovery::Requeue(requeued)) => {
                    ledger.store_idea(requeued, now_ms).await?;
                    recovered.requeued += 1;
                }
                Some(Recovery::Fail(failed)) => {
                    ledger.store_idea(failed, now_ms).await?;
                    ledger
                        .append_by(
                            Subject::project(),
                            EventKind::IdeaFailed,
                            (&failed.submitter, Some(idea::PLANNER_SESSION.to_owned())),
                            Some(failed.id.clone()),
                            now_ms,
                        )
                        .await?;
                    recovered.failed += 1;
                }
                None => {}
            }
            ledger.commit().await?;
        }
        let earliest: Option<i64> =
            sqlx::query_scalar("SELECT min(updated_at_ms) FROM ideas WHERE state = 'planning'")
                .fetch_one(&self.pool)
                .await?;
        recovered.next_ms = earliest.map(|since| since.cast_unsigned().saturating_add(lease_ms));

        Ok(recovered)
    }

    async fn propose_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        run_ms: u64,
        proposal: &Proposal,
        at_ms: u64,
    ) -> Result<bool, SyncError> {
        self.end_planning(
            project,
            (id, run_ms),
            |planning| idea::propose(planning, proposal),
            EventKind::IdeaProposed,
            at_ms,
        )
        .await
    }

    async fn accept_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        acceptance: Acceptance,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Accepted, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let found = ledger.find_idea(id).await?;
        let applied = idea::accept(ledger.role(), found.as_ref(), &acceptance.proposal)?;
        let number = match acceptance.milestone {
            Filing::Existing(number) => number,
            Filing::New(milestone) => ledger.insert_milestone(&milestone).await?,
        };
        let mut tasks = acceptance.tasks;
        for planned in &mut tasks {
            planned.task.draft.milestone = number;
        }
        let entries = ledger.insert_planned(&mut tasks).await?.value;
        let created: Vec<u64> = entries.iter().map(|entry| entry.task.number).collect();
        ledger
            .append(
                Subject::project(),
                EventKind::IdeaAccepted,
                actor,
                None,
                Some(idea::accepted_body(id, number, &created)),
                at_ms,
            )
            .await?;
        ledger.store_idea(&applied, at_ms).await?;
        ledger.commit().await?;

        Ok(Accepted {
            idea: idea::answer(applied),
            milestone: number,
            tasks: entries,
        })
    }

    async fn reject_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        reason: &str,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Idea, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let found = ledger.find_idea(id).await?;
        let (rejected, body) = idea::reject(ledger.role(), found.as_ref(), reason)?;
        ledger.store_idea(&rejected, at_ms).await?;
        ledger
            .append(
                Subject::project(),
                EventKind::IdeaRejected,
                actor,
                None,
                Some(body),
                at_ms,
            )
            .await?;
        ledger.commit().await?;

        Ok(idea::answer(rejected))
    }

    async fn fail_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        run_ms: u64,
        reason: &str,
        at_ms: u64,
    ) -> Result<bool, SyncError> {
        self.end_planning(
            project,
            (id, run_ms),
            |planning| idea::fail(planning, reason),
            EventKind::IdeaFailed,
            at_ms,
        )
        .await
    }

    async fn proposal_snapshot(&self, project: &ProjectAccess) -> Result<Snapshot, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let tasks: Vec<(i64, String)> =
            sqlx::query_as("SELECT number, status FROM tasks WHERE project_id = $1")
                .bind(stored.id)
                .fetch_all(&mut *read)
                .await?;
        let milestones: Vec<(i64, String)> =
            sqlx::query_as("SELECT number, status FROM milestones WHERE project_id = $1")
                .bind(stored.id)
                .fetch_all(&mut *read)
                .await?;
        let edges: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT d.task_number, d.depends_on FROM task_dependencies d JOIN tasks t ON \
             t.project_id = d.project_id AND t.number = d.task_number AND t.status = 'open' WHERE \
             d.project_id = $1 ORDER BY d.depends_on, d.task_number",
        )
        .bind(stored.id)
        .fetch_all(&mut *read)
        .await?;
        let (next_task, next_milestone): (i64, i64) = sqlx::query_as(
            "SELECT next_task_number, next_milestone_number FROM projects WHERE id = $1",
        )
        .bind(stored.id)
        .fetch_one(&mut *read)
        .await?;
        let tasks = tasks
            .into_iter()
            .map(|(number, status)| {
                Ok((
                    number.cast_unsigned(),
                    dependency::rule_status(record::status_of(&status)?),
                ))
            })
            .collect::<Result<BTreeMap<_, _>, SyncError>>()?;

        Ok(Snapshot {
            graph: OpenGraph {
                edges: edges
                    .into_iter()
                    .map(|(task, depends_on)| Edge {
                        depends_on: depends_on.cast_unsigned(),
                        task: task.cast_unsigned(),
                    })
                    .collect(),
                tasks: tasks
                    .iter()
                    .filter(|(_, status)| **status == RuleStatus::Open)
                    .map(|(number, _)| *number)
                    .collect(),
            },
            milestones: milestones
                .into_iter()
                .map(|(number, status)| {
                    Ok((
                        number.cast_unsigned(),
                        record::milestone_status_of(&status)?,
                    ))
                })
                .collect::<Result<_, SyncError>>()?,
            next_milestone: next_milestone.cast_unsigned(),
            next_task: next_task.cast_unsigned(),
            repositories: stored.project.repositories,
            tasks,
        })
    }

    async fn idea(&self, project: &ProjectAccess, id: &IdeaId) -> Result<Idea, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let row = sqlx::query(concat!(
            "SELECT ",
            record::idea_columns!(),
            " FROM ideas i JOIN projects p ON p.id = i.project_id WHERE i.project_id = $1 AND \
             i.id = $2"
        ))
        .bind(stored.id)
        .bind(id.as_str())
        .fetch_optional(&mut *read)
        .await?;

        Ok(row
            .as_ref()
            .map(record::idea_of)
            .transpose()?
            .map(idea::answer)
            .ok_or(Refusal::IdeaNotFound)?)
    }

    async fn ideas(&self, project: &ProjectAccess, limit: usize) -> Result<Vec<Idea>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let rows = sqlx::query(concat!(
            "SELECT ",
            record::idea_columns!(),
            " FROM ideas i JOIN projects p ON p.id = i.project_id WHERE i.project_id = $1 ORDER \
             BY i.submitted_at_ms DESC, i.id DESC LIMIT $2"
        ))
        .bind(stored.id)
        .bind(record::limit(limit))
        .fetch_all(&mut *read)
        .await?;

        Ok(rows
            .iter()
            .map(record::idea_of)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(idea::answer)
            .collect())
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
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let task = ledger.entry(number).await?.task;
        task::check_open(&task)?;
        task::check_not_spike(&task)?;
        task::check_not_review(&task)?;
        if !change.is_of(&task) {
            if task.kind == TaskKind::Checkpoint {
                let (graph, _) = ledger.open_graph().await?;
                checkpoint::check_kind(&graph, &task, change.kind)?;
            }
            ledger.set_kind(number, &change).await?;
            ledger
                .append(
                    Subject::task(number),
                    EventKind::TaskKindChanged,
                    actor,
                    session,
                    Some(change.event_body()),
                    at_ms,
                )
                .await?;
        }
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(entry)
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
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let task = ledger.entry(number).await?.task;
        task::check_open(&task)?;
        let change = request.decide(task.blocked.as_ref(), at_ms);
        if let Some(change) = &change {
            if let Some(blocked) = &change.blocked {
                ledger.check_wait(number, &blocked.waits_on, actor).await?;
            } else {
                ledger.touch_claim(number, at_ms).await?;
            }
            ledger.set_blocked(number, change.blocked.as_ref()).await?;
            ledger
                .append(
                    Subject::task(number),
                    change.kind,
                    actor,
                    session,
                    change.body.clone(),
                    at_ms,
                )
                .await?;
        }
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok((entry, change.is_some()))
    }

    async fn milestones(&self, project: &ProjectAccess) -> Result<Vec<Milestone>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;

        record::milestones(&mut read, stored.id).await
    }

    async fn milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        limits: MilestoneLimits,
        staleness: Staleness,
    ) -> Result<MilestoneView, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let (id, found) = record::milestone(&mut read, stored.id, number)
            .await?
            .ok_or(SyncError::Refused(Refusal::MilestoneNotFound(number)))?;
        let open = sqlx::query(entries!(
            "WHERE t.project_id = $1 AND t.milestone_id = $2 AND t.status = 'open' ORDER BY \
             t.number"
        ))
        .bind(stored.id)
        .bind(id)
        .fetch_all(&mut *read)
        .await?;
        let mut tasks: Vec<TaskEntry> = open
            .iter()
            .map(record::entry_of)
            .collect::<Result<_, _>>()?;
        let mut counts = Counts::default();
        for entry in &tasks {
            counts.count(entry.state(staleness));
        }
        let closed_counts: Vec<(String, i64)> = sqlx::query_as(
            "SELECT status, count(*) FROM tasks WHERE project_id = $1 AND milestone_id = $2 AND \
             status <> 'open' GROUP BY status",
        )
        .bind(stored.id)
        .bind(id)
        .fetch_all(&mut *read)
        .await?;
        for (status, count) in &closed_counts {
            counts.add(record::closed_state(status)?, count.cast_unsigned());
        }
        let closed = sqlx::query(entries!(
            "WHERE t.project_id = $1 AND t.milestone_id = $2 AND t.status <> 'open' ORDER BY \
             t.closed_at_ms DESC, t.number DESC LIMIT $3"
        ))
        .bind(stored.id)
        .bind(id)
        .bind(record::limit(
            limits
                .tasks
                .saturating_sub(tasks.len())
                .max(limits.closed_tasks),
        ))
        .fetch_all(&mut *read)
        .await?;
        for row in &closed {
            tasks.push(record::entry_of(row)?);
        }
        let total = usize::try_from(counts.total()).unwrap_or(usize::MAX);
        let (tasks, more_tasks) =
            milestone::shown_tasks(tasks, limits.tasks, limits.closed_tasks, total);
        let events = record::latest_events(
            &mut read,
            events!("WHERE project_id = $1 AND milestone_id = $2 ORDER BY seq DESC LIMIT $3"),
            stored.id,
            Some(id.cast_unsigned()),
            record::limit(limits.events),
        )
        .await?;
        let unmet = record::unmet(&mut read, stored.id, &tasks).await?;
        let milestones = record::milestones(&mut read, stored.id).await?;
        let (dependencies, dependents) = milestone::neighbors(number, &milestones);

        Ok(MilestoneView {
            dependencies,
            dependents,
            entry: MilestoneEntry {
                counts,
                milestone: found,
            },
            events,
            more_tasks,
            tasks,
            unmet,
        })
    }

    async fn create_milestone(
        &self,
        project: &ProjectAccess,
        milestone: NewMilestone,
    ) -> Result<Milestone, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let number = ledger.insert_milestone(&milestone).await?;
        let created = ledger.milestone(number).await?;
        ledger.commit().await?;

        Ok(created)
    }

    async fn edit_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        edit: MilestoneEdit,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let current = ledger.milestone(number).await?;
        milestone::check_open(&current)?;
        if let Some(text) = edit.apply(&current) {
            ledger.store_milestone_text(number, &text).await?;
            ledger
                .append(
                    Subject::milestone(number),
                    EventKind::MilestoneEdited,
                    actor,
                    None,
                    None,
                    at_ms,
                )
                .await?;
        }
        let edited = ledger.milestone(number).await?;
        ledger.commit().await?;

        Ok(edited)
    }

    async fn move_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        placement: ag_sync_types::milestone::Placement,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let moved = ledger
            .move_milestone(number, placement, actor, session, at_ms)
            .await?;
        ledger.commit().await?;

        Ok(moved)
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
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let milestones = ledger.milestones().await?;
        let current = milestone::named(number, &milestones)?;
        let planned = milestone::plan_dependencies(current, &change, |other| {
            milestones
                .iter()
                .find(|found| found.number == other)
                .map(|found| found.status)
        })?;
        milestone::check_cycle(number, &planned, &milestones)?;
        for removed in planned.removed {
            ledger.delete_milestone_dependency(number, removed).await?;
            ledger
                .append(
                    Subject::milestone(number),
                    EventKind::MilestoneDependencyRemoved,
                    actor,
                    session.clone(),
                    Some(milestone::dependency_event_body(removed)),
                    at_ms,
                )
                .await?;
        }
        for added in planned.added {
            ledger
                .insert_milestone_dependency(number, added, at_ms)
                .await?;
            ledger
                .append(
                    Subject::milestone(number),
                    EventKind::MilestoneDependencyAdded,
                    actor,
                    session.clone(),
                    Some(milestone::dependency_event_body(added)),
                    at_ms,
                )
                .await?;
        }
        let changed = ledger.milestone(number).await?;
        ledger.commit().await?;

        Ok(changed)
    }

    async fn close_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        (status, criteria_met): (MilestoneStatus, Option<&[u64]>),
        actor: &Account,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let open = ledger.milestone(number).await?;
        milestone::check_open(&open)?;
        let kind = milestone::closure(status)?;
        let confirmed = milestone::confirms_closure(&open, status, criteria_met)?;
        ledger
            .store_milestone_status(number, status, Some(at_ms), confirmed)
            .await?;
        ledger
            .append(Subject::milestone(number), kind, actor, None, None, at_ms)
            .await?;
        let closed = ledger.milestone(number).await?;
        ledger.commit().await?;

        Ok(closed)
    }

    async fn reopen_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        milestone::check_closed(&ledger.milestone(number).await?)?;
        ledger
            .store_milestone_status(number, MilestoneStatus::Open, None, false)
            .await?;
        ledger
            .append(
                Subject::milestone(number),
                EventKind::MilestoneReopened,
                actor,
                None,
                None,
                at_ms,
            )
            .await?;
        let reopened = ledger.milestone(number).await?;
        ledger.commit().await?;

        Ok(reopened)
    }

    async fn claim_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: ClaimRequest,
    ) -> Result<Claimed, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let mut request = ledger.checked_worker(request).await?;
        request.takeover_decision = ledger.decision(Topic::Takeover).await?.is_some();
        let current = ledger.entry(number).await?;
        let decision = claim::decide(&current, &request, &project.project.key)?;
        let released = AutomaticRelease::standing(&ledger.claim_events(number).await?);
        claim::check_settled(
            &ledger.held_entries().await?,
            &request,
            Some(&current),
            released.as_ref(),
        )?;
        ledger.grant(number, &request, decision).await?;
        let passed = ledger
            .note_time_box(number, &request.account, request.staleness.now_ms)
            .await?;
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(Claimed {
            entry,
            passed,
            released,
            replaced: current.hold,
        })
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
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let session = ledger.proven_session(number, &proof).await?;
        ledger.touch_claim(number, at_ms).await?;
        ledger.mark_held(number, note.held).await?;
        let seq = ledger
            .append(
                Subject::task(number),
                EventKind::NoteAdded,
                actor,
                session,
                Some(note.text),
                at_ms,
            )
            .await?;
        let passed = ledger.note_time_box(number, actor, at_ms).await?;
        ledger.commit().await?;

        Ok(Noted { passed, seq })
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
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let session = ledger.proven_session(number, &proof).await?;
        let task = ledger.entry(number).await?.task;
        let produced = ledger.produced(number).await?;
        checkpoint::check_finish(&task, &produced, &finish)?;
        finish.check_spike(&task)?;
        let review = finish.check_review(&task)?;
        let planned = match &review {
            Some(report) => {
                let needs = review::needs(report);
                let mut facts = Facts {
                    produced: produced.clone(),
                    ..Facts::default()
                };
                for other in needs.tasks {
                    if let Some(status) = ledger.task_status(other).await? {
                        facts.statuses.insert(other, status);
                    }
                }
                for concerned in needs.milestones {
                    if let Some(found) = ledger.find_milestone(concerned).await? {
                        facts.milestones.insert(concerned, found);
                    }
                }

                Some(review::plan(&task, report, &facts, at_ms)?)
            }
            None => None,
        };
        let confirmed = finish.confirms(&task, ledger.is_closing_check(number).await?)?;
        let rewired = if task.kind != TaskKind::Checkpoint {
            let links = ledger.links(number).await?;
            link::check_result(&links, finish.result_url.as_deref())?;
            Vec::new()
        } else if finish.nothing_needed {
            Vec::new()
        } else {
            let (graph, _) = ledger.open_graph().await?;
            checkpoint::rewire(number, &checkpoint::open_numbers(&produced), &graph.edges)?
        };
        task.check_gate(&project.project.key, When::AtLanding)?;
        if let (Some(report), Some(plan)) = (review, planned) {
            let earlier = ledger.lens_open_tasks(plan.lens).await?;
            let mut proposed = Vec::with_capacity(plan.proposals.len());
            for proposal in &plan.proposals {
                proposed.push(ledger.insert_task(proposal).await?);
            }
            let still_open = review::still_open(&earlier, &report);
            ledger
                .insert_review_record(
                    &report.record(plan.lens, number, at_ms, still_open, &proposed),
                )
                .await?;
            ledger
                .append(
                    Subject::task(number),
                    EventKind::ReviewRecorded,
                    actor,
                    session.clone(),
                    Some(plan.lens.as_str().to_owned()),
                    at_ms,
                )
                .await?;
        }
        let summary = finish.summary.clone();
        ledger
            .close(number, TaskStatus::Done, finish, confirmed, at_ms)
            .await?;
        ledger
            .append(
                Subject::task(number),
                EventKind::TaskFinished,
                actor,
                session.clone(),
                Some(summary),
                at_ms,
            )
            .await?;
        for added in rewired {
            ledger
                .insert_dependency(added.task, added.depends_on, at_ms)
                .await?;
            ledger
                .append(
                    Subject::task(added.task),
                    EventKind::TaskDependencyAdded,
                    actor,
                    session.clone(),
                    Some(dependency::event_body(added.depends_on)),
                    at_ms,
                )
                .await?;
        }
        let settled = ledger
            .settle_emptied_milestone(number, project.project.owner, (actor, session), at_ms)
            .await?;
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(ClosedTask { entry, settled })
    }

    async fn linked_tasks(
        &self,
        pull_request: &ClosedPullRequest,
        owners: &[u64],
    ) -> Result<Vec<LinkedTask>, SyncError> {
        let owners: Vec<i64> = owners.iter().copied().map(record::bound).collect();
        let rows = sqlx::query(
            "SELECT p.key, p.owner_github_id, p.repositories, t.number, l.target FROM task_links \
             l JOIN tasks t ON t.project_id = l.project_id AND t.number = l.task_number JOIN \
             projects p ON p.id = t.project_id WHERE p.owner_github_id = ANY($1) AND t.status = \
             'open' AND l.target LIKE '%/pull/%' ORDER BY p.key, t.number",
        )
        .bind(owners)
        .fetch_all(&self.pool)
        .await?;
        let mut linked = Vec::new();
        for row in &rows {
            let repositories: Vec<String> = record::column(row, "repositories")?;
            let target: String = record::column(row, "target")?;
            if pull_request.is_of(&repositories) && pull_request.is_at(&target) {
                let number: i64 = record::column(row, "number")?;
                linked.push(LinkedTask {
                    number: number.cast_unsigned(),
                    project: record::project_id_of(row)?,
                });
            }
        }

        Ok(linked)
    }

    async fn apply_pull_request(
        &self,
        project: &ProjectAccess,
        number: u64,
        pull_request: &ClosedPullRequest,
        at_ms: u64,
    ) -> Result<Applied, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let TaskEntry { hold, task, .. } = ledger.entry(number).await?;
        if !pull_request.is_of(&ledger.project().await?.repositories) {
            return Ok(Applied::Unchanged);
        }
        let links = ledger.links(number).await?;
        let outcome = pull_request.decide(&task, &links, &ledger.notes(number).await?);
        let owner = project.project.owner;
        let actor = ledger.holder_or_owner(hold, owner).await?;
        let (applied, kind, body) = match outcome {
            PullRequestOutcome::Nothing => return Ok(Applied::Unchanged),
            PullRequestOutcome::Note(body) => (Applied::Noted, EventKind::NoteAdded, body),
            PullRequestOutcome::Finish(finish) => {
                let summary = finish.summary.clone();
                ledger
                    .close(number, TaskStatus::Done, finish, false, at_ms)
                    .await?;

                (Applied::Finished, EventKind::TaskFinished, summary)
            }
        };
        ledger
            .append(Subject::task(number), kind, &actor, None, Some(body), at_ms)
            .await?;
        if applied == Applied::Finished {
            ledger
                .settle_emptied_milestone(number, owner, (&actor, None), at_ms)
                .await?;
        }
        ledger.commit().await?;

        Ok(applied)
    }

    async fn report_activity(
        &self,
        project: &ProjectAccess,
        number: u64,
        proof: SecretHash,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        ledger.proven_session(number, &proof).await?;
        ledger.touch_claim(number, at_ms).await?;

        ledger.commit().await
    }

    async fn release_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        releaser: Releaser,
        actor: &Account,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let (session, note) = match releaser {
            Releaser::Holder { note, proof } => {
                (ledger.proven_session(number, &proof).await?, note)
            }
            Releaser::Administrator => {
                claim::check_held(&ledger.entry(number).await?)?;

                (None, None)
            }
        };
        ledger.end_claim(number, at_ms).await?;
        ledger
            .append(
                Subject::task(number),
                EventKind::ClaimReleased,
                actor,
                session,
                note,
                at_ms,
            )
            .await?;
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(entry)
    }

    async fn cancel_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        cancellation: &Cancellation,
        actor: &Account,
        at_ms: u64,
    ) -> Result<ClosedTask, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        task::check_open(&ledger.entry(number).await?.task)?;
        ledger
            .close(
                number,
                TaskStatus::Canceled,
                cancellation.outcome(),
                false,
                at_ms,
            )
            .await?;
        ledger
            .append(
                Subject::task(number),
                EventKind::TaskCanceled,
                actor,
                cancellation.session.clone(),
                Some(cancellation.reason.clone()),
                at_ms,
            )
            .await?;
        let settled = ledger
            .settle_emptied_milestone(
                number,
                project.project.owner,
                (actor, cancellation.session.clone()),
                at_ms,
            )
            .await?;
        let entry = ledger.entry(number).await?;
        ledger.commit().await?;

        Ok(ClosedTask { entry, settled })
    }

    async fn start_work(
        &self,
        project: &ProjectAccess,
        mut work: Work,
    ) -> Result<Started, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        work.claim.takeover_decision = ledger.decision(Topic::Takeover).await?.is_some();
        let project = ledger.project().await?;
        let tasks = match work.named_number() {
            Some(number) => ledger.find_entry(number).await?.into_iter().collect(),
            None => ledger.open_entries().await?,
        };
        let milestones = ledger.milestones().await?;
        let session_repository = repository::of_session(&project.repositories, &work.repository);
        let (number, created) = match work::decide(&work, &project.id.key, &tasks, &milestones)? {
            Start::Claim { decision, number } => {
                ledger.grant(number, &work.claim, decision).await?;
                let unnamed = ledger.entry(number).await?.task.repository.is_none();
                if let Some(named) = session_repository.filter(|_| unnamed) {
                    ledger
                        .name_repository(
                            number,
                            (&named, None),
                            &work.claim.account,
                            work.claim.session.clone(),
                            work.claim.staleness.now_ms,
                        )
                        .await?;
                }

                (number, false)
            }
            Start::Create { milestone, wording } => {
                let task = NewTask {
                    body: None,
                    follows_up: None,
                    kind: KindChange::default(),
                    links: Vec::new(),
                    claim: Some(work.claim.clone()),
                    creator: work.claim.account.clone(),
                    depends_on: Vec::new(),
                    draft: wording.under(milestone),
                    guard: None,
                    repository: session_repository,
                    session: None,
                    staleness: work.claim.staleness,
                };
                let number = ledger.insert_task(&task).await?;
                ledger
                    .grant(number, &work.claim, ClaimDecision::Fresh)
                    .await?;

                (number, true)
            }
        };
        let entry = ledger.entry(number).await?;
        let (dependencies, links) = if created {
            (Vec::new(), Vec::new())
        } else {
            (
                ledger.dependency_entries(number).await?,
                ledger.links(number).await?,
            )
        };
        let open = ledger.open_entries().await?;
        let unmet = ledger.unmet(&open).await?;
        ledger.commit().await?;
        let milestone = milestone::named(entry.task.milestone, &milestones)?.clone();

        Ok(Started {
            created,
            dependencies,
            entry,
            links,
            milestone,
            open,
            project,
            unmet,
        })
    }

    async fn members(&self, project: &ProjectAccess, now_ms: u64) -> Result<Members, SyncError> {
        invitation::members(&self.pool, project, now_ms).await
    }

    async fn member_logins(&self, project: &ProjectAccess) -> Result<Vec<KnownLogin>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;

        invitation::member_logins(&mut read, stored.id).await
    }

    async fn invite(
        &self,
        project: &ProjectAccess,
        invitation: Invitation,
    ) -> Result<Invitation, SyncError> {
        invitation::invite(&self.pool, project, invitation).await
    }

    async fn revoke_invitation(
        &self,
        project: &ProjectAccess,
        id: &InvitationId,
        now_ms: u64,
    ) -> Result<(), SyncError> {
        invitation::revoke(&self.pool, project, id, now_ms).await
    }

    async fn invitations(&self, invitee: u64, now_ms: u64) -> Result<Vec<Received>, SyncError> {
        invitation::received(&self.pool, invitee, now_ms).await
    }

    async fn accept_invitation(
        &self,
        invitee: u64,
        id: &InvitationId,
        now_ms: u64,
    ) -> Result<Project, SyncError> {
        invitation::accept(&self.pool, invitee, id, now_ms).await
    }

    async fn decline_invitation(
        &self,
        invitee: u64,
        id: &InvitationId,
        now_ms: u64,
    ) -> Result<(), SyncError> {
        invitation::decline(&self.pool, invitee, id, now_ms).await
    }

    async fn remove_member(
        &self,
        project: &ProjectAccess,
        departing: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Departure, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let role = ledger.member_role(departing).await?;
        let departure = member::check_removal(project.member, ledger.role(), departing, role)?;
        for (number, login) in ledger.claims_held_by(departing).await? {
            ledger.end_claim(number, at_ms).await?;
            ledger
                .append(
                    Subject::task(number),
                    EventKind::ClaimReleased,
                    actor,
                    None,
                    Some(departure.note(&login)),
                    at_ms,
                )
                .await?;
        }
        for (number, change) in ledger.waits_ended_by(departing).await? {
            ledger.set_blocked(number, change.blocked.as_ref()).await?;
            ledger
                .append(
                    Subject::task(number),
                    change.kind,
                    actor,
                    None,
                    change.body,
                    at_ms,
                )
                .await?;
        }
        ledger.delete_member(departing).await?;
        ledger.commit().await?;

        Ok(departure)
    }

    async fn transfer_ownership(
        &self,
        project: &ProjectAccess,
        heir: u64,
    ) -> Result<(), SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        // Only the owner locks another member's row.
        member::check_owner(ledger.role())?;
        let role = ledger.member_role(heir).await?;
        member::check_transfer(project.member, ledger.role(), heir, role)?;
        ledger.hand_ownership(project.member, heir).await?;
        ledger.commit().await
    }

    async fn project_heads(&self) -> Result<Vec<ProjectHead>, SyncError> {
        let rows: Vec<(String, i64, i64, i64)> = sqlx::query_as(
            "SELECT key, owner_github_id, next_event_seq - 1, (SELECT count(*) FROM \
             project_members m WHERE m.project_id = projects.id) FROM projects ORDER BY key",
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|(key, owner, latest_seq, members)| {
                Ok(ProjectHead {
                    latest_seq: latest_seq.cast_unsigned(),
                    members: members.cast_unsigned(),
                    project: ProjectId {
                        key: ProjectKey::parse(&key)
                            .ok()
                            .ok_or_else(failure::undecodable)?,
                        owner: owner.cast_unsigned(),
                    },
                })
            })
            .collect()
    }

    async fn onboarding_funnel(&self, window: Window) -> Result<OnboardingFunnel, SyncError> {
        let (created, connected, set_up, claimed, done): (i64, i64, i64, i64, i64) =
            sqlx::query_as(FUNNEL)
                .bind(record::bound(window.from_ms))
                .bind(record::bound(window.to_ms))
                .fetch_one(&self.pool)
                .await?;

        Ok(OnboardingFunnel {
            agent_connected: connected.cast_unsigned(),
            created: created.cast_unsigned(),
            from_ms: window.from_ms,
            repository_set_up: set_up.cast_unsigned(),
            task_claimed: claimed.cast_unsigned(),
            task_done: done.cast_unsigned(),
            to_ms: window.to_ms,
        })
    }

    async fn insert_notice(
        &self,
        project: &ProjectAccess,
        key: NoticeKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        ledger.entry(key.task).await?;
        let inserted = ledger
            .insert_notice(&Notice::new(key, due_at_ms, now_ms))
            .await?;
        ledger.commit().await?;

        Ok(inserted)
    }

    async fn due_notices(&self, now_ms: u64, limit: usize) -> Result<Vec<DueNotice>, SyncError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            record::notice_columns!(),
            ", p.key, p.owner_github_id FROM question_notices n JOIN projects p ON p.id = \
             n.project_id WHERE n.status = 'pending' AND n.due_at_ms <= $1 ORDER BY n.due_at_ms, \
             p.key, n.task_number, n.set_at_ms LIMIT $2"
        ))
        .bind(record::bound(now_ms))
        .bind(record::limit(limit))
        .fetch_all(&self.pool)
        .await?;

        rows.iter()
            .map(|row| {
                let project: String = record::column(row, "key")?;
                let owner: i64 = record::column(row, "owner_github_id")?;

                Ok(DueNotice {
                    notice: record::notice_of(row)?,
                    project: ProjectId {
                        key: ProjectKey::parse(&project)
                            .ok()
                            .ok_or_else(failure::undecodable)?,
                        owner: owner.cast_unsigned(),
                    },
                })
            })
            .collect()
    }

    async fn finish_notice(
        &self,
        project: &ProjectAccess,
        key: NoticeKey,
        ending: NoticeEnding,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let changed = ledger
            .find_notice(key)
            .await?
            .and_then(|notice| notice.ended(ending, now_ms));
        if let Some(changed) = &changed {
            ledger.store_notice(changed).await?;
        }
        ledger.commit().await?;

        Ok(changed.is_some())
    }

    async fn reschedule_notice(
        &self,
        project: &ProjectAccess,
        key: NoticeKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let changed = ledger
            .find_notice(key)
            .await?
            .and_then(|notice| notice.rescheduled(due_at_ms, now_ms));
        if let Some(changed) = &changed {
            ledger.store_notice(changed).await?;
        }
        ledger.commit().await?;

        Ok(changed.is_some())
    }

    async fn due_closures(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<DueNotice<ClosureKey>>, SyncError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            record::closure_columns!(),
            ", p.key, p.owner_github_id FROM closure_notices n JOIN projects p ON p.id = \
             n.project_id WHERE n.status = 'pending' AND n.due_at_ms <= $1 ORDER BY n.due_at_ms, \
             p.key, n.milestone_number, n.closed_at_ms LIMIT $2"
        ))
        .bind(record::bound(now_ms))
        .bind(record::limit(limit))
        .fetch_all(&self.pool)
        .await?;

        rows.iter()
            .map(|row| {
                let project: String = record::column(row, "key")?;
                let owner: i64 = record::column(row, "owner_github_id")?;

                Ok(DueNotice {
                    notice: record::closure_of(row)?,
                    project: ProjectId {
                        key: ProjectKey::parse(&project)
                            .ok()
                            .ok_or_else(failure::undecodable)?,
                        owner: owner.cast_unsigned(),
                    },
                })
            })
            .collect()
    }

    async fn finish_closure(
        &self,
        project: &ProjectAccess,
        key: ClosureKey,
        ending: NoticeEnding,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let changed = ledger
            .find_closure(key)
            .await?
            .and_then(|notice| notice.ended(ending, now_ms));
        if let Some(changed) = &changed {
            ledger.store_closure(changed).await?;
        }
        ledger.commit().await?;

        Ok(changed.is_some())
    }

    async fn reschedule_closure(
        &self,
        project: &ProjectAccess,
        key: ClosureKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let changed = ledger
            .find_closure(key)
            .await?
            .and_then(|notice| notice.rescheduled(due_at_ms, now_ms));
        if let Some(changed) = &changed {
            ledger.store_closure(changed).await?;
        }
        ledger.commit().await?;

        Ok(changed.is_some())
    }

    async fn insert_stale_notice(
        &self,
        project: &ProjectAccess,
        key: StaleKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        ledger.entry(key.task).await?;
        let inserted = ledger
            .insert_stale_notice(&Notice::new(key, due_at_ms, now_ms))
            .await?;
        ledger.commit().await?;

        Ok(inserted)
    }

    async fn due_stale_notices(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<DueNotice<StaleKey>>, SyncError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            record::stale_columns!(),
            ", p.key, p.owner_github_id FROM stale_claim_notices n JOIN projects p ON p.id = \
             n.project_id WHERE n.status = 'pending' AND n.due_at_ms <= $1 ORDER BY n.due_at_ms, \
             p.key, n.task_number, n.quiet_since_ms, n.reminder LIMIT $2"
        ))
        .bind(record::bound(now_ms))
        .bind(record::limit(limit))
        .fetch_all(&self.pool)
        .await?;

        rows.iter()
            .map(|row| {
                let project: String = record::column(row, "key")?;
                let owner: i64 = record::column(row, "owner_github_id")?;

                Ok(DueNotice {
                    notice: record::stale_of(row)?,
                    project: ProjectId {
                        key: ProjectKey::parse(&project)
                            .ok()
                            .ok_or_else(failure::undecodable)?,
                        owner: owner.cast_unsigned(),
                    },
                })
            })
            .collect()
    }

    async fn finish_stale_notice(
        &self,
        project: &ProjectAccess,
        key: StaleKey,
        ending: NoticeEnding,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let changed = ledger
            .find_stale_notice(key)
            .await?
            .and_then(|notice| notice.ended(ending, now_ms));
        if let Some(changed) = &changed {
            ledger.store_stale_notice(changed).await?;
        }
        ledger.commit().await?;

        Ok(changed.is_some())
    }

    async fn reschedule_stale_notice(
        &self,
        project: &ProjectAccess,
        key: StaleKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let changed = ledger
            .find_stale_notice(key)
            .await?
            .and_then(|notice| notice.rescheduled(due_at_ms, now_ms));
        if let Some(changed) = &changed {
            ledger.store_stale_notice(changed).await?;
        }
        ledger.commit().await?;

        Ok(changed.is_some())
    }

    async fn undelivered_notices(&self, project: &ProjectAccess) -> Result<u64, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;

        count_undelivered(&mut read, stored.id).await
    }

    async fn other_claims(
        &self,
        project: &ProjectAccess,
        handled: u64,
        staleness: Staleness,
        limit: usize,
    ) -> Result<OtherClaims, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let session: Option<Option<String>> = sqlx::query_scalar(
            "SELECT session FROM events WHERE project_id = $1 AND task_number = $2 AND kind = \
             ANY($3) ORDER BY seq DESC LIMIT 1",
        )
        .bind(stored.id)
        .bind(record::bound(handled))
        .bind(claim::HANDLING_EVENTS.map(EventKind::as_str))
        .fetch_optional(&mut *read)
        .await?;
        let held = record::held_by(&mut read, stored.id, project.member).await?;

        Ok(OtherClaims::of(
            &held,
            project.member,
            (handled, session.flatten().as_deref()),
            staleness,
            limit,
        ))
    }

    async fn account_waits(
        &self,
        project: &ProjectAccess,
        login: &str,
        limit: usize,
    ) -> Result<AccountWaits, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;

        record::account_waits(&mut read, stored.id, (project.member, login), limit).await
    }

    async fn next_waits(&self, limit: usize) -> Result<Vec<NextWait>, SyncError> {
        let rows = sqlx::query(
            "SELECT p.key, p.owner_github_id, t.number, t.blocked_check_at_ms, \
             t.blocked_waits_on_github_id FROM tasks t JOIN projects p ON p.id = t.project_id \
             WHERE t.status = 'open' AND t.blocked_check_at_ms IS NOT NULL AND \
             (t.blocked_waits_on = 'date' OR (t.blocked_waits_on = 'person' AND NOT EXISTS \
             (SELECT 1 FROM wait_notices n WHERE n.project_id = t.project_id AND n.task_number = \
             t.number AND n.check_at_ms = t.blocked_check_at_ms))) ORDER BY \
             t.blocked_check_at_ms, p.key, t.number LIMIT $1",
        )
        .bind(record::limit(limit))
        .fetch_all(&self.pool)
        .await?;

        rows.iter()
            .map(|row| {
                let check_at_ms: i64 = record::column(row, "blocked_check_at_ms")?;
                let recipient: Option<i64> = record::column(row, "blocked_waits_on_github_id")?;
                let task: i64 = record::column(row, "number")?;

                Ok(NextWait {
                    check_at_ms: check_at_ms.cast_unsigned(),
                    project: record::project_id_of(row)?,
                    recipient_github_id: recipient.map(i64::cast_unsigned),
                    task: task.cast_unsigned(),
                })
            })
            .collect()
    }

    async fn end_date_wait(
        &self,
        project: &ProjectAccess,
        number: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let task = ledger.entry(number).await?.task;
        let Some(change) = wait::date_passed(&task, now_ms) else {
            return Ok(false);
        };
        let actor = ledger.blocked_by(number).await?.unwrap_or(task.created_by);
        ledger.set_blocked(number, change.blocked.as_ref()).await?;
        ledger.touch_claim(number, now_ms).await?;
        ledger
            .append_by(
                Subject::task(number),
                change.kind,
                (&actor, Some(wait::SESSION.to_owned())),
                change.body,
                now_ms,
            )
            .await?;
        ledger.commit().await?;

        Ok(true)
    }

    async fn next_claim_releases(
        &self,
        stale_after_ms: u64,
        limit: usize,
    ) -> Result<Vec<NextRelease>, SyncError> {
        let rows = sqlx::query(concat!(
            "SELECT p.key, p.owner_github_id, t.number, (SELECT max(e.at_ms) FROM events e WHERE \
             e.project_id = c.project_id AND e.task_number = c.task_number AND e.kind = \
             'note_added' AND e.session = $1) AS warned_at_ms, ",
            record::blocked!(),
            ", ",
            record::holder!(),
            " FROM claims c JOIN tasks t ON t.project_id = c.project_id AND t.number = \
             c.task_number JOIN projects p ON p.id = c.project_id WHERE c.ended_at_ms IS NULL"
        ))
        .bind(claim::RELEASE_SESSION)
        .fetch_all(&self.pool)
        .await?;
        let mut releases = Vec::with_capacity(rows.len());
        for row in &rows {
            let blocked = record::blocked_of(row)?;
            let project = record::project_id_of(row)?;
            let task: i64 = record::column(row, "number")?;
            let warned_at_ms: Option<i64> = record::column(row, "warned_at_ms")?;
            releases.extend(record::hold_of(row)?.map(|hold| {
                let quiet = QuietClaim {
                    blocked: blocked.as_ref(),
                    hold: &hold,
                    stale_after_ms,
                    warned_at_ms: warned_at_ms.map(i64::cast_unsigned),
                };

                NextRelease {
                    at_ms: quiet.next().0,
                    project,
                    task: task.cast_unsigned(),
                }
            }));
        }

        Ok(claim::earliest_releases(releases, limit))
    }

    async fn advance_claim_release(
        &self,
        project: &ProjectAccess,
        number: u64,
        staleness: Staleness,
    ) -> Result<Option<ReleaseStep>, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let entry = ledger.entry(number).await?;
        let warned_at_ms = ledger.claim_warning(number).await?;
        let Some(event) = QuietClaim::of(&entry, warned_at_ms, staleness.stale_after_ms)
            .and_then(|quiet| quiet.due(staleness.now_ms))
        else {
            return Ok(None);
        };
        if event.step == ReleaseStep::Release {
            ledger.end_claim(number, staleness.now_ms).await?;
        }
        ledger
            .append_by(
                Subject::task(number),
                event.kind,
                (&event.actor, Some(claim::RELEASE_SESSION.to_owned())),
                Some(event.body),
                staleness.now_ms,
            )
            .await?;
        ledger.commit().await?;

        Ok(Some(event.step))
    }

    async fn claim_warnings(
        &self,
        project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, u64>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let warnings: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT e.task_number, max(e.at_ms) FROM claims c JOIN events e ON e.project_id = \
             c.project_id AND e.task_number = c.task_number WHERE c.project_id = $1 AND \
             c.ended_at_ms IS NULL AND e.kind = 'note_added' AND e.session = $2 GROUP BY \
             e.task_number",
        )
        .bind(stored.id)
        .bind(claim::RELEASE_SESSION)
        .fetch_all(&mut *read)
        .await?;

        Ok(warnings
            .into_iter()
            .map(|(task, at_ms)| (task.cast_unsigned(), at_ms.cast_unsigned()))
            .collect())
    }

    async fn empty_milestones(
        &self,
        project: &ProjectAccess,
    ) -> Result<Vec<EmptyMilestone>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let empty = record::empty_milestones(&mut read, Some(stored.id)).await?;

        Ok(empty.into_iter().map(|(_, milestone)| milestone).collect())
    }

    async fn next_closing_checks(&self, limit: usize) -> Result<Vec<NextCheck>, SyncError> {
        let mut read = self.read().await?;
        let empty = record::empty_milestones(&mut read, None).await?;

        Ok(empty_milestone::earliest_checks(empty, limit))
    }

    async fn file_closing_check(
        &self,
        project: &ProjectAccess,
        milestone: u64,
        now_ms: u64,
    ) -> Result<Option<u64>, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let filed = ledger
            .file_missing_check(milestone, project.project.owner, now_ms)
            .await?;
        ledger.commit().await?;

        Ok(filed)
    }

    async fn released_tasks(
        &self,
        project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, ReleasedTask>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let rows = sqlx::query(events!(
            "WHERE project_id = $1 AND kind = 'claim_released' AND session = $2 AND seq IN \
             (SELECT max(e.seq) FROM tasks t JOIN events e ON e.project_id = t.project_id AND \
             e.task_number = t.number WHERE t.project_id = $1 AND t.status = 'open' AND e.kind IN \
             ('task_claimed', 'claim_taken_over', 'claim_released') GROUP BY t.number)"
        ))
        .bind(stored.id)
        .bind(claim::RELEASE_SESSION)
        .fetch_all(&mut *read)
        .await?;
        let mut releases = Vec::with_capacity(rows.len());
        for row in &rows {
            let event = record::event(row)?;
            releases.extend(event.task.zip(AutomaticRelease::of(&event)));
        }
        let numbers: Vec<u64> = releases.iter().map(|(number, _)| *number).collect();
        let mut links = record::latest_links(&mut read, stored.id, &numbers).await?;

        Ok(releases
            .into_iter()
            .map(|(number, release)| {
                let link = links.remove(&number);

                (number, ReleasedTask { link, release })
            })
            .collect())
    }

    async fn followed_tasks(
        &self,
        project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, Followed>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let rows: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT DISTINCT f.number, f.kind, f.status FROM tasks t JOIN tasks f ON f.project_id \
             = t.project_id AND f.number = t.follows_up WHERE t.project_id = $1 AND t.status = \
             'open' AND t.kind = 'bug'",
        )
        .bind(stored.id)
        .fetch_all(&mut *read)
        .await?;

        rows.into_iter()
            .map(|(number, kind, status)| {
                Ok((
                    number.cast_unsigned(),
                    Followed {
                        kind: record::kind_from(&kind)?,
                        status: record::status_of(&status)?,
                    },
                ))
            })
            .collect()
    }

    async fn insert_wait_notice(
        &self,
        project: &ProjectAccess,
        key: WaitKey,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let task = ledger.entry(key.task).await?.task;
        if wait::awaited_block(&task, key).is_none() {
            return Ok(false);
        }
        let inserted = ledger
            .insert_wait_notice(&Notice::new(key, now_ms, now_ms))
            .await?;
        ledger.commit().await?;

        Ok(inserted)
    }

    async fn next_wait_notices(&self, limit: usize) -> Result<Vec<DueNotice<WaitKey>>, SyncError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            record::wait_notice_columns!(),
            ", p.key, p.owner_github_id FROM wait_notices n JOIN projects p ON p.id = \
             n.project_id WHERE n.status = 'pending' ORDER BY n.due_at_ms, p.key, n.task_number, \
             n.check_at_ms LIMIT $1"
        ))
        .bind(record::limit(limit))
        .fetch_all(&self.pool)
        .await?;

        rows.iter()
            .map(|row| {
                Ok(DueNotice {
                    notice: record::wait_notice_of(row)?,
                    project: record::project_id_of(row)?,
                })
            })
            .collect()
    }

    async fn change_wait_notice(
        &self,
        project: &ProjectAccess,
        key: WaitKey,
        change: NoticeChange,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let changed = ledger
            .find_wait_notice(key)
            .await?
            .and_then(|notice| notice.changed(change, now_ms));
        if let Some(changed) = &changed {
            ledger.store_wait_notice(changed).await?;
        }
        ledger.commit().await?;

        Ok(changed.is_some())
    }

    async fn sent_wait_notices(
        &self,
        recipient_github_id: u64,
        after_ms: u64,
    ) -> Result<Vec<SentWait>, SyncError> {
        let rows = sqlx::query(
            "SELECT p.key, p.owner_github_id, n.task_number, n.updated_at_ms FROM wait_notices n \
             JOIN projects p ON p.id = n.project_id WHERE n.status = 'sent' AND \
             n.recipient_github_id = $1 AND n.updated_at_ms > $2 ORDER BY n.updated_at_ms DESC, \
             p.key, n.task_number",
        )
        .bind(record::bound(recipient_github_id))
        .bind(record::bound(after_ms))
        .fetch_all(&self.pool)
        .await?;

        rows.iter()
            .map(|row| {
                let sent_at_ms: i64 = record::column(row, "updated_at_ms")?;
                let task: i64 = record::column(row, "task_number")?;

                Ok(SentWait {
                    project: record::project_id_of(row)?.key,
                    sent_at_ms: sent_at_ms.cast_unsigned(),
                    task: task.cast_unsigned(),
                })
            })
            .collect()
    }

    async fn insert_decision_digest(
        &self,
        project: &ProjectAccess,
        key: DigestKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let (connection, id) = ledger.connection();
        if decided::find(connection, id, key.through_seq)
            .await?
            .is_none()
        {
            return Err(notice::no_such_decision().into());
        }
        let digest = Notice::new(key, due_at_ms, now_ms);
        let inserted = decided::insert_digest(connection, id, &digest).await?;
        ledger.commit().await?;

        Ok(inserted)
    }

    async fn decision_digests(
        &self,
        project: &ProjectAccess,
    ) -> Result<Vec<Notice<DigestKey>>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;

        decided::digests(&mut read, stored.id).await
    }

    async fn due_decision_digests(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<DueNotice<DigestKey>>, SyncError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            decided::digest_columns!(),
            ", p.key, p.owner_github_id FROM decision_digests n JOIN projects p ON p.id = \
             n.project_id WHERE n.status = 'pending' AND n.due_at_ms <= $1 ORDER BY n.due_at_ms, \
             p.key, n.through_seq LIMIT $2"
        ))
        .bind(record::bound(now_ms))
        .bind(record::limit(limit))
        .fetch_all(&self.pool)
        .await?;

        rows.iter()
            .map(|row| {
                Ok(DueNotice {
                    notice: decided::digest_of(row)?,
                    project: record::project_id_of(row)?,
                })
            })
            .collect()
    }

    async fn change_decision_digest(
        &self,
        project: &ProjectAccess,
        key: DigestKey,
        change: NoticeChange,
        now_ms: u64,
    ) -> Result<bool, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        let (connection, id) = ledger.connection();
        let changed = decided::find_digest(connection, id, key)
            .await?
            .and_then(|digest| digest.changed(change, now_ms));
        if let Some(changed) = &changed {
            decided::store_digest(connection, id, changed).await?;
        }
        ledger.commit().await?;

        Ok(changed.is_some())
    }

    async fn create_token(&self, token: NewToken) -> Result<Token, SyncError> {
        let record = &token.token;
        sqlx::query(
            "DELETE FROM tokens WHERE github_id = $1 AND expires_at_ms IS NOT NULL AND \
             expires_at_ms <= $2",
        )
        .bind(record.account.github_id.cast_signed())
        .bind(record.created_at_ms.cast_signed())
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "INSERT INTO tokens (hash, id, github_id, github_login, name, created_at_ms, \
             last_used_at_ms, project_key, expires_at_ms) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, \
             $9) ON CONFLICT (hash) DO UPDATE SET id = excluded.id, github_id = \
             excluded.github_id, github_login = excluded.github_login, name = excluded.name, \
             created_at_ms = excluded.created_at_ms, last_used_at_ms = excluded.last_used_at_ms, \
             project_key = excluded.project_key, expires_at_ms = excluded.expires_at_ms",
        )
        .bind(token.hash.as_bytes())
        .bind(&record.id)
        .bind(record.account.github_id.cast_signed())
        .bind(&record.account.github_login)
        .bind(&record.name)
        .bind(record.created_at_ms.cast_signed())
        .bind(record.last_used_at_ms.map(u64::cast_signed))
        .bind(record.project_key.as_ref().map(ProjectKey::as_str))
        .bind(record.expires_at_ms.map(u64::cast_signed))
        .execute(&self.pool)
        .await?;

        Ok(token.token)
    }

    async fn list_tokens(&self, github_id: u64) -> Result<Vec<Token>, SyncError> {
        let rows = sqlx::query(
            "SELECT id, github_id, github_login, name, created_at_ms, last_used_at_ms FROM tokens \
             WHERE github_id = $1 AND expires_at_ms IS NULL ORDER BY created_at_ms DESC, id DESC",
        )
        .bind(record::bound(github_id))
        .fetch_all(&self.pool)
        .await?;
        let mut tokens = Vec::with_capacity(rows.len());
        for row in &rows {
            let github_id: i64 = record::column(row, "github_id")?;
            let created_at_ms: i64 = record::column(row, "created_at_ms")?;
            let last_used_at_ms: Option<i64> = record::column(row, "last_used_at_ms")?;
            tokens.push(Token {
                account: Account {
                    github_id: github_id.cast_unsigned(),
                    github_login: record::column(row, "github_login")?,
                },
                created_at_ms: created_at_ms.cast_unsigned(),
                expires_at_ms: None,
                id: record::column(row, "id")?,
                last_used_at_ms: last_used_at_ms.map(i64::cast_unsigned),
                name: record::column(row, "name")?,
                project_key: None,
            });
        }

        Ok(tokens)
    }

    async fn revoke_token(&self, github_id: u64, token_id: &str) -> Result<(), SyncError> {
        sqlx::query("DELETE FROM tokens WHERE github_id = $1 AND id = $2")
            .bind(record::bound(github_id))
            .bind(token_id)
            .execute(&self.pool)
            .await?;

        Ok(())
    }

    async fn revoke_all_tokens(&self, github_id: u64) -> Result<(), SyncError> {
        sqlx::query("DELETE FROM tokens WHERE github_id = $1")
            .bind(record::bound(github_id))
            .execute(&self.pool)
            .await?;

        Ok(())
    }

    async fn authenticate(
        &self,
        hash: SecretHash,
        now_ms: u64,
    ) -> Result<Option<AuthenticatedToken>, SyncError> {
        let row = sqlx::query(
            "SELECT github_id, github_login, last_used_at_ms, project_key FROM tokens WHERE hash \
             = $1 AND (expires_at_ms IS NULL OR expires_at_ms > $2)",
        )
        .bind(hash.as_bytes())
        .bind(now_ms.cast_signed())
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let github_id: i64 = record::column(&row, "github_id")?;
        let last_used_at_ms: Option<i64> = record::column(&row, "last_used_at_ms")?;
        let raw_project_key: Option<String> = record::column(&row, "project_key")?;
        let project_key = match raw_project_key {
            Some(key) => Some(
                ProjectKey::parse(&key)
                    .ok()
                    .ok_or_else(failure::undecodable)?,
            ),
            None => None,
        };
        // Recording the use only when the stored last use is still the one
        // read makes the read and the write one step: a concurrent request
        // that recorded its use first wins, as it would under a lock.
        if token::records_use(last_used_at_ms.map(i64::cast_unsigned), now_ms) {
            sqlx::query(
                "UPDATE tokens SET last_used_at_ms = $2 WHERE hash = $1 AND last_used_at_ms IS \
                 NOT DISTINCT FROM $3",
            )
            .bind(hash.as_bytes())
            .bind(now_ms.cast_signed())
            .bind(last_used_at_ms)
            .execute(&self.pool)
            .await?;
        }

        Ok(Some(AuthenticatedToken {
            account: Account {
                github_id: github_id.cast_unsigned(),
                github_login: record::column(&row, "github_login")?,
            },
            project_key,
        }))
    }

    async fn add_roster_member(&self, login: &str, now_ms: u64) -> Result<RosterMember, SyncError> {
        roster::add(&self.pool, login, now_ms).await
    }

    async fn roster(&self) -> Result<Vec<RosterMember>, SyncError> {
        roster::list(&self.pool).await
    }

    async fn remove_roster_member(&self, id: u64) -> Result<(), SyncError> {
        roster::remove(&self.pool, id).await
    }

    async fn create_roster_token(&self, token: NewToken) -> Result<Token, SyncError> {
        roster::create_token(&self.pool, token).await
    }

    async fn report_worker(
        &self,
        github_id: u64,
        report: WorkerReport,
        now_ms: u64,
    ) -> Result<Reported, SyncError> {
        worker::report(&self.pool, github_id, report, now_ms).await
    }

    async fn workers(&self, github_id: u64) -> Result<Vec<Reported>, SyncError> {
        worker::list(&self.pool, github_id).await
    }

    async fn worker_claims(&self, github_id: u64) -> Result<Vec<WorkerClaim>, SyncError> {
        worker::claims(&self.pool, github_id).await
    }

    async fn remove_worker(
        &self,
        github_id: u64,
        name: &str,
        now_ms: u64,
    ) -> Result<(), SyncError> {
        worker::remove(&self.pool, github_id, name, now_ms).await
    }

    async fn report_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
        report: UsageReport,
        reporter: &Account,
        at_ms: u64,
    ) -> Result<UsageChange, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        ledger.entry(number).await?;
        let (connection, id) = ledger.connection();
        let held = usage_rows::list(connection, id, number).await?;
        let change = usage::report(held, report, reporter, at_ms)?;
        if let Some(stored) = &change.stored {
            usage_rows::store(connection, id, number, stored).await?;
        }
        ledger.commit().await?;

        Ok(change)
    }

    async fn remove_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
        source: (u64, &str),
    ) -> Result<UsageChange, SyncError> {
        let mut ledger = Ledger::lock(&self.pool, project).await?;
        ledger.entry(number).await?;
        let role = ledger.role();
        let (connection, id) = ledger.connection();
        let held = usage_rows::list(connection, id, number).await?;
        let change = usage::remove(held, source, (project.member, role))?;
        if let Some(earlier) = &change.earlier {
            usage_rows::delete(connection, id, number, earlier).await?;
        }
        ledger.commit().await?;

        Ok(change)
    }

    async fn task_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
    ) -> Result<Vec<SourceUsage>, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        record::entry(&mut read, stored.id, number)
            .await?
            .ok_or(Refusal::TaskNotFound(number))?;

        usage_rows::list(&mut read, stored.id, number).await
    }

    async fn milestone_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
    ) -> Result<MilestoneUsage, SyncError> {
        let mut read = self.read().await?;
        let stored = record::existing_project(&mut read, project).await?;
        let (milestone, _) = record::milestone(&mut read, stored.id, number)
            .await?
            .ok_or(Refusal::MilestoneNotFound(number))?;

        usage_rows::of_milestone(&mut read, stored.id, milestone).await
    }
}
