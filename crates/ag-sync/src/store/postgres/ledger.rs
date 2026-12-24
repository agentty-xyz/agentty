//! One change to a project: a transaction that holds the project's lock,
//! the row of `projects` locked `FOR UPDATE`, from its first statement to
//! its commit. The same statement finds the project only through the asking
//! account's row of `project_members`, which it locks `FOR KEY SHARE`, so a
//! change that removes that member and this one wait for each other. Task and
//! milestone numbers and event `seq`s come from the counters on that row, so
//! two changes can neither take the same number nor leave a gap.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ag_sync_types::block::{self, Change};
use ag_sync_types::checkpoint::OpenGraph;
use ag_sync_types::decision as standing;
use ag_sync_types::decision_change::PersonAnswer;
use ag_sync_types::decision_record::{DecisionRecord, Planned};
use ag_sync_types::dependency::Edge;
use ag_sync_types::human_input::{Kind, Topic, When};
use ag_sync_types::idea::Idea;
use ag_sync_types::milestone::Placement;
use ag_sync_types::model::{
    Blocked, EventKind, HumanInput, HumanInputRecorded, MemberRole, MilestoneStatus, Spike,
    SpikeOutcome, StandingDecision, TaskKind, TaskLink, Wait,
};
use ag_sync_types::review::{Lens, ReviewRecord, ReviewSchedule};
use ag_sync_types::roadmap::Unmet;
use sqlx::types::Json;
use sqlx::{PgConnection, Postgres, Transaction};

use crate::body::FiledFollowUp;
use crate::domain::account::Account;
use crate::domain::automatic_release::CLAIM_EVENTS_READ;
use crate::domain::block_wait::{self, Standing};
use crate::domain::claim::{self, ClaimDecision, ClaimRequest, HeldChange};
use crate::domain::decision_change::{DecisionChange, Filed};
use crate::domain::decision_record::DecisionQuery;
use crate::domain::dependency::Cost;
use crate::domain::event::{Event, Subject};
use crate::domain::idea::IdeaId;
use crate::domain::milestone::{self, AutomaticClosure, Milestone, MilestoneText, Settlement};
use crate::domain::notice::{self, ClosureKey, Notice, NoticeKey, StaleKey, WaitKey};
use crate::domain::project::{Project, ProjectAccess};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{self, Finish, Hold, KindChange, Task, TaskEntry, TaskStatus};
use crate::domain::time_box::{self, Passed};
use crate::domain::{
    checkpoint, closing_check, decision_change, decision_record, dependency, guard, pull_request,
    repair, repository,
};
use crate::store::postgres::record::{self, bound, column, decision_columns, events};
use crate::store::postgres::{decided, invitation};
use crate::store::{AnswerRecorded, Costed, EmptiedMilestone, NewMilestone, NewTask, PlannedTask};

/// A project's change in progress. Dropping it without
/// [`Ledger::commit`] rolls everything back.
pub(crate) struct Ledger {
    /// The `id` of the project's row.
    project: i64,
    /// The number the next milestone takes.
    next_milestone: u64,
    /// The number the next task takes.
    next_number: u64,
    /// The `seq` the next event takes.
    next_seq: u64,
    /// The asking account's role in the project.
    role: MemberRole,
    transaction: Transaction<'static, Postgres>,
}

impl Ledger {
    /// Begins a change to the project `access` names, waiting for its lock,
    /// when its account is one of the project's members.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, for a project the account is not a
    /// member of too.
    pub(crate) async fn lock(
        pool: &sqlx::PgPool,
        access: &ProjectAccess,
    ) -> Result<Self, SyncError> {
        Self::lock_in(pool.begin().await?, access).await
    }

    /// Locks the project `access` names inside an already-started
    /// `transaction`.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, for a project the account is not a
    /// member of too.
    pub(crate) async fn lock_in(
        mut transaction: Transaction<'static, Postgres>,
        access: &ProjectAccess,
    ) -> Result<Self, SyncError> {
        let row = record::bind_access(
            sqlx::query(record::member_project!(
                "p.id, p.next_task_number, p.next_milestone_number, p.next_event_seq, m.role",
                " FOR UPDATE OF p FOR KEY SHARE OF m"
            )),
            access,
        )
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(row) = row else {
            return Err(Refusal::ProjectNotFound.into());
        };
        let next_number: i64 = column(&row, "next_task_number")?;
        let next_milestone: i64 = column(&row, "next_milestone_number")?;
        let next_seq: i64 = column(&row, "next_event_seq")?;
        let role: String = column(&row, "role")?;

        Ok(Self {
            project: column(&row, "id")?,
            next_milestone: next_milestone.cast_unsigned(),
            next_number: next_number.cast_unsigned(),
            next_seq: next_seq.cast_unsigned(),
            role: invitation::role_of(&role)?,
            transaction,
        })
    }

    /// Returns the change's connection and the `id` of the project's row, for
    /// the statements of a table that a module of its own keeps.
    pub(crate) fn connection(&mut self) -> (&mut PgConnection, i64) {
        (&mut self.transaction, self.project)
    }

    /// Returns the asking account's role in the project.
    pub(crate) fn role(&self) -> MemberRole {
        self.role
    }

    /// Returns the role of the account `github_id` in the project, locking
    /// its member row `FOR UPDATE`, or `None` when it is no member.
    pub(crate) async fn member_role(
        &mut self,
        github_id: u64,
    ) -> Result<Option<MemberRole>, SyncError> {
        let role: Option<String> = sqlx::query_scalar(
            "SELECT role FROM project_members WHERE project_id = $1 AND github_id = $2 FOR UPDATE",
        )
        .bind(self.project)
        .bind(bound(github_id))
        .fetch_optional(&mut *self.transaction)
        .await?;

        role.as_deref().map(invitation::role_of).transpose()
    }

    /// Returns the number of each task of the project whose live claim the
    /// account `github_id` holds, ascending, with the login the claim
    /// recorded.
    pub(crate) async fn claims_held_by(
        &mut self,
        github_id: u64,
    ) -> Result<Vec<(u64, String)>, SyncError> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT task_number, github_login FROM claims WHERE project_id = $1 AND github_id = \
             $2 AND ended_at_ms IS NULL ORDER BY task_number",
        )
        .bind(self.project)
        .bind(bound(github_id))
        .fetch_all(&mut *self.transaction)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(number, login)| (number.cast_unsigned(), login))
            .collect())
    }

    /// Returns what the account `departing` leaving the project does to each
    /// block that waits on it, as [`block::depart`] decides, with the task's
    /// number, ascending.
    pub(crate) async fn waits_ended_by(
        &mut self,
        departing: u64,
    ) -> Result<Vec<(u64, Change)>, SyncError> {
        let numbers: Vec<i64> = sqlx::query_scalar(
            "SELECT number FROM tasks WHERE project_id = $1 AND status = 'open' AND \
             blocked_waits_on_github_id = $2 ORDER BY number",
        )
        .bind(self.project)
        .bind(bound(departing))
        .fetch_all(&mut *self.transaction)
        .await?;
        let mut changes = Vec::new();
        for number in numbers {
            let number = number.cast_unsigned();
            let blocked = self.entry(number).await?.task.blocked;
            changes.extend(
                blocked
                    .and_then(|blocked| block::depart(&blocked, departing))
                    .map(|change| (number, change)),
            );
        }

        Ok(changes)
    }

    /// Decides whether `actor` may block task `number` on `wait`, as
    /// [`block_wait::check`] does. The member's row is read without a lock: a
    /// change that removes a member holds the project's lock, as this one
    /// does.
    pub(crate) async fn check_wait(
        &mut self,
        number: u64,
        wait: &Wait,
        actor: &Account,
    ) -> Result<(), SyncError> {
        let Wait::Person { github_id, .. } = wait else {
            return Ok(());
        };
        let (is_member, others): (bool, i64) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM project_members WHERE project_id = $1 AND github_id = \
             $2), (SELECT count(*) FROM tasks t WHERE t.project_id = $1 AND t.status = 'open' AND \
             t.blocked_waits_on_github_id = $2 AND t.number <> $3 AND lower((SELECT e.actor FROM \
             events e WHERE e.project_id = $1 AND e.task_number = t.number AND e.kind = \
             'task_blocked' ORDER BY e.seq DESC LIMIT 1) COLLATE \"C\") = lower($4 COLLATE \"C\"))",
        )
        .bind(self.project)
        .bind(bound(*github_id))
        .bind(bound(number))
        .bind(&actor.github_login)
        .fetch_one(&mut *self.transaction)
        .await?;
        let standing = Standing {
            is_member,
            others: others.cast_unsigned(),
        };

        Ok(block_wait::check(wait, actor, standing)?)
    }

    /// Makes the owner `owner` a `member` and the member `heir` the project's
    /// `owner`, in that order so that `project_members_one_owner` holds
    /// after each statement, and `heir` the owner on the project's row.
    pub(crate) async fn hand_ownership(&mut self, owner: u64, heir: u64) -> Result<(), SyncError> {
        for (github_id, role) in [(owner, MemberRole::Member), (heir, MemberRole::Owner)] {
            sqlx::query(
                "UPDATE project_members SET role = $3 WHERE project_id = $1 AND github_id = $2",
            )
            .bind(self.project)
            .bind(bound(github_id))
            .bind(role.as_str())
            .execute(&mut *self.transaction)
            .await?;
        }
        sqlx::query("UPDATE projects SET owner_github_id = $2 WHERE id = $1")
            .bind(self.project)
            .bind(bound(heir))
            .execute(&mut *self.transaction)
            .await?;

        Ok(())
    }

    /// Inserts the pending notice `notice` unless its key has a row, and
    /// returns whether it did.
    pub(crate) async fn insert_notice(&mut self, notice: &Notice) -> Result<bool, SyncError> {
        let done = sqlx::query(
            "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, attempts, \
             due_at_ms, created_at_ms, updated_at_ms) VALUES ($1, $2, $3, 'pending', 0, $4, $5, \
             $5) ON CONFLICT (project_id, task_number, set_at_ms) DO NOTHING",
        )
        .bind(self.project)
        .bind(notice.key.task.cast_signed())
        .bind(notice.key.set_at_ms.cast_signed())
        .bind(notice.due_at_ms.cast_signed())
        .bind(notice.created_at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;

        Ok(done.rows_affected() == 1)
    }

    /// Returns the notice `key`, locking its row `FOR UPDATE`, if the project
    /// has it.
    pub(crate) async fn find_notice(
        &mut self,
        key: NoticeKey,
    ) -> Result<Option<Notice>, SyncError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            record::notice_columns!(),
            " FROM question_notices n WHERE n.project_id = $1 AND n.task_number = $2 AND \
             n.set_at_ms = $3 FOR UPDATE"
        ))
        .bind(self.project)
        .bind(bound(key.task))
        .bind(bound(key.set_at_ms))
        .fetch_optional(&mut *self.transaction)
        .await?;

        row.as_ref().map(record::notice_of).transpose()
    }

    /// Stores what `notice` changed: its status, outcome, attempts, due
    /// time, and update time.
    pub(crate) async fn store_notice(&mut self, notice: &Notice) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE question_notices SET status = $4, outcome = $5, attempts = $6, due_at_ms = \
             $7, updated_at_ms = $8 WHERE project_id = $1 AND task_number = $2 AND set_at_ms = $3",
        )
        .bind(self.project)
        .bind(notice.key.task.cast_signed())
        .bind(notice.key.set_at_ms.cast_signed())
        .bind(notice.status.as_str())
        .bind(notice.outcome.map(notice::outcome_name))
        .bind(notice.attempts.cast_signed())
        .bind(notice.due_at_ms.cast_signed())
        .bind(notice.updated_at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Inserts the pending milestone-closed notice `notice`.
    pub(crate) async fn insert_closure(
        &mut self,
        notice: &Notice<ClosureKey>,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "INSERT INTO closure_notices (project_id, milestone_number, closed_at_ms, status, \
             attempts, due_at_ms, created_at_ms, updated_at_ms) VALUES ($1, $2, $3, 'pending', 0, \
             $4, $5, $5)",
        )
        .bind(self.project)
        .bind(notice.key.milestone.cast_signed())
        .bind(notice.key.closed_at_ms.cast_signed())
        .bind(notice.due_at_ms.cast_signed())
        .bind(notice.created_at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Returns the milestone-closed notice `key`, locking its row `FOR
    /// UPDATE`, if the project has it.
    pub(crate) async fn find_closure(
        &mut self,
        key: ClosureKey,
    ) -> Result<Option<Notice<ClosureKey>>, SyncError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            record::closure_columns!(),
            " FROM closure_notices n WHERE n.project_id = $1 AND n.milestone_number = $2 AND \
             n.closed_at_ms = $3 FOR UPDATE"
        ))
        .bind(self.project)
        .bind(bound(key.milestone))
        .bind(bound(key.closed_at_ms))
        .fetch_optional(&mut *self.transaction)
        .await?;

        row.as_ref().map(record::closure_of).transpose()
    }

    /// Stores what `notice` changed: its status, outcome, attempts, due
    /// time, and update time.
    pub(crate) async fn store_closure(
        &mut self,
        notice: &Notice<ClosureKey>,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE closure_notices SET status = $4, outcome = $5, attempts = $6, due_at_ms = $7, \
             updated_at_ms = $8 WHERE project_id = $1 AND milestone_number = $2 AND closed_at_ms \
             = $3",
        )
        .bind(self.project)
        .bind(notice.key.milestone.cast_signed())
        .bind(notice.key.closed_at_ms.cast_signed())
        .bind(notice.status.as_str())
        .bind(notice.outcome.map(notice::outcome_name))
        .bind(notice.attempts.cast_signed())
        .bind(notice.due_at_ms.cast_signed())
        .bind(notice.updated_at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Inserts the pending stale-claim notice `notice` unless its key has a
    /// row, and returns whether it did.
    pub(crate) async fn insert_stale_notice(
        &mut self,
        notice: &Notice<StaleKey>,
    ) -> Result<bool, SyncError> {
        let done = sqlx::query(
            "INSERT INTO stale_claim_notices (project_id, task_number, quiet_since_ms, reminder, \
             status, attempts, due_at_ms, created_at_ms, updated_at_ms) VALUES ($1, $2, $3, $4, \
             'pending', 0, $5, $6, $6) ON CONFLICT (project_id, task_number, quiet_since_ms, \
             reminder) DO NOTHING",
        )
        .bind(self.project)
        .bind(notice.key.task.cast_signed())
        .bind(notice.key.quiet_since_ms.cast_signed())
        .bind(notice.key.reminder)
        .bind(notice.due_at_ms.cast_signed())
        .bind(notice.created_at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;

        Ok(done.rows_affected() == 1)
    }

    /// Returns the stale-claim notice `key`, locking its row `FOR UPDATE`, if
    /// the project has it.
    pub(crate) async fn find_stale_notice(
        &mut self,
        key: StaleKey,
    ) -> Result<Option<Notice<StaleKey>>, SyncError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            record::stale_columns!(),
            " FROM stale_claim_notices n WHERE n.project_id = $1 AND n.task_number = $2 AND \
             n.quiet_since_ms = $3 AND n.reminder = $4 FOR UPDATE"
        ))
        .bind(self.project)
        .bind(bound(key.task))
        .bind(bound(key.quiet_since_ms))
        .bind(key.reminder)
        .fetch_optional(&mut *self.transaction)
        .await?;

        row.as_ref().map(record::stale_of).transpose()
    }

    /// Stores what `notice` changed: its status, outcome, attempts, due
    /// time, and update time.
    pub(crate) async fn store_stale_notice(
        &mut self,
        notice: &Notice<StaleKey>,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE stale_claim_notices SET status = $5, outcome = $6, attempts = $7, due_at_ms = \
             $8, updated_at_ms = $9 WHERE project_id = $1 AND task_number = $2 AND quiet_since_ms \
             = $3 AND reminder = $4",
        )
        .bind(self.project)
        .bind(notice.key.task.cast_signed())
        .bind(notice.key.quiet_since_ms.cast_signed())
        .bind(notice.key.reminder)
        .bind(notice.status.as_str())
        .bind(notice.outcome.map(notice::outcome_name))
        .bind(notice.attempts.cast_signed())
        .bind(notice.due_at_ms.cast_signed())
        .bind(notice.updated_at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Inserts the pending wait notice `notice` unless its task and date have
    /// a row, and returns whether it did.
    pub(crate) async fn insert_wait_notice(
        &mut self,
        notice: &Notice<WaitKey>,
    ) -> Result<bool, SyncError> {
        let done = sqlx::query(
            "INSERT INTO wait_notices (project_id, task_number, check_at_ms, recipient_github_id, \
             status, attempts, due_at_ms, created_at_ms, updated_at_ms) VALUES ($1, $2, $3, $4, \
             'pending', 0, $5, $6, $6) ON CONFLICT (project_id, task_number, check_at_ms) DO \
             NOTHING",
        )
        .bind(self.project)
        .bind(notice.key.task.cast_signed())
        .bind(notice.key.check_at_ms.cast_signed())
        .bind(notice.key.recipient_github_id.cast_signed())
        .bind(notice.due_at_ms.cast_signed())
        .bind(notice.created_at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;

        Ok(done.rows_affected() == 1)
    }

    /// Returns the wait notice `key`, locking its row `FOR UPDATE`, if the
    /// project has it.
    pub(crate) async fn find_wait_notice(
        &mut self,
        key: WaitKey,
    ) -> Result<Option<Notice<WaitKey>>, SyncError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            record::wait_notice_columns!(),
            " FROM wait_notices n WHERE n.project_id = $1 AND n.task_number = $2 AND \
             n.check_at_ms = $3 AND n.recipient_github_id = $4 FOR UPDATE"
        ))
        .bind(self.project)
        .bind(bound(key.task))
        .bind(bound(key.check_at_ms))
        .bind(bound(key.recipient_github_id))
        .fetch_optional(&mut *self.transaction)
        .await?;

        row.as_ref().map(record::wait_notice_of).transpose()
    }

    /// Stores what `notice` changed: its status, outcome, attempts, due
    /// time, and update time.
    pub(crate) async fn store_wait_notice(
        &mut self,
        notice: &Notice<WaitKey>,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE wait_notices SET status = $4, outcome = $5, attempts = $6, due_at_ms = $7, \
             updated_at_ms = $8 WHERE project_id = $1 AND task_number = $2 AND check_at_ms = $3",
        )
        .bind(self.project)
        .bind(notice.key.task.cast_signed())
        .bind(notice.key.check_at_ms.cast_signed())
        .bind(notice.status.as_str())
        .bind(notice.outcome.map(notice::outcome_name))
        .bind(notice.attempts.cast_signed())
        .bind(notice.due_at_ms.cast_signed())
        .bind(notice.updated_at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Returns the login of the account that blocked task `number` last, if
    /// the log says.
    pub(crate) async fn blocked_by(&mut self, number: u64) -> Result<Option<String>, SyncError> {
        Ok(sqlx::query_scalar(
            "SELECT actor FROM events WHERE project_id = $1 AND task_number = $2 AND kind = \
             'task_blocked' ORDER BY seq DESC LIMIT 1",
        )
        .bind(self.project)
        .bind(bound(number))
        .fetch_optional(&mut *self.transaction)
        .await?)
    }

    /// Returns when Sync last warned on task `number` that it releases a claim,
    /// if it ever did.
    pub(crate) async fn claim_warning(&mut self, number: u64) -> Result<Option<u64>, SyncError> {
        let warned_at_ms: Option<i64> = sqlx::query_scalar(
            "SELECT max(at_ms) FROM events WHERE project_id = $1 AND task_number = $2 AND kind = \
             'note_added' AND session = $3",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(claim::RELEASE_SESSION)
        .fetch_one(&mut *self.transaction)
        .await?;

        Ok(warned_at_ms.map(i64::cast_unsigned))
    }

    /// Returns the latest [`CLAIM_EVENTS_READ`] events of task `number`'s
    /// claims, oldest first.
    pub(crate) async fn claim_events(&mut self, number: u64) -> Result<Vec<Event>, SyncError> {
        record::latest_events(
            &mut self.transaction,
            events!(
                "WHERE project_id = $1 AND task_number = $2 AND kind IN ('task_claimed', \
                 'claim_taken_over', 'claim_released') ORDER BY seq DESC LIMIT $3"
            ),
            self.project,
            Some(number),
            CLAIM_EVENTS_READ.try_into().unwrap_or(i64::MAX),
        )
        .await
    }

    /// Returns the notes of task `number`, oldest first.
    pub(crate) async fn notes(&mut self, number: u64) -> Result<Vec<Event>, SyncError> {
        record::latest_events(
            &mut self.transaction,
            events!(
                "WHERE project_id = $1 AND task_number = $2 AND kind = 'note_added' ORDER BY seq \
                 DESC LIMIT $3"
            ),
            self.project,
            Some(number),
            i64::MAX,
        )
        .await
    }

    /// Returns the login of the creator of the project's latest task that is
    /// stored with `github_id` as its creator's identifier, if there is one.
    pub(crate) async fn creator_login(
        &mut self,
        github_id: u64,
    ) -> Result<Option<String>, SyncError> {
        Ok(sqlx::query_scalar(
            "SELECT created_by FROM tasks WHERE project_id = $1 AND created_by_github_id = $2 \
             ORDER BY number DESC LIMIT 1",
        )
        .bind(self.project)
        .bind(bound(github_id))
        .fetch_optional(&mut *self.transaction)
        .await?)
    }

    /// Returns the account Sync acts as by itself: that of `hold`, else the
    /// project's owner, `owner`, as [`pull_request::actor`] names it.
    pub(crate) async fn holder_or_owner(
        &mut self,
        hold: Option<Hold>,
        owner: u64,
    ) -> Result<Account, SyncError> {
        let login = self.creator_login(owner).await?;

        Ok(pull_request::actor(hold, owner, login))
    }

    /// Returns whether task `number` is the closing check of the milestone it
    /// is in, as [`closing_check::is_check`] tells one by its `task_created`
    /// event.
    pub(crate) async fn is_closing_check(&mut self, number: u64) -> Result<bool, SyncError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM events e JOIN tasks t ON t.project_id = e.project_id \
             AND t.number = e.task_number AND t.milestone_id = e.milestone_id WHERE e.project_id \
             = $1 AND e.task_number = $2 AND e.kind = $3 AND e.session = $4)",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(EventKind::TaskCreated.as_str())
        .bind(closing_check::SESSION)
        .fetch_one(&mut *self.transaction)
        .await?)
    }

    /// Settles the milestone of task `number`, which has just closed, when
    /// that leaves it none open, as [`milestone::automatic_closure`] decides,
    /// and returns it as it stands then. A close stores the status, appends
    /// the event the closure names with the automatic body, as `actor` with
    /// the `session` label, and queues the owner's notice, due at once; a
    /// closing check is filed as the project's owner, `owner`.
    pub(crate) async fn settle_emptied_milestone(
        &mut self,
        number: u64,
        owner: u64,
        (actor, session): (&Account, Option<String>),
        at_ms: u64,
    ) -> Result<Option<EmptiedMilestone>, SyncError> {
        let milestone = self.entry(number).await?.task.milestone;
        let found = self.milestone(milestone).await?;
        let tasks = record::milestone_tasks(&mut self.transaction, self.project, milestone).await?;
        let scheduled = self.is_review_home(milestone).await?;
        let closing = self.is_closing_check(number).await?.then_some(number);
        let Some(settlement) = milestone::automatic_closure(&found, &tasks, closing, scheduled)
        else {
            return Ok(None);
        };
        let check = match settlement {
            Settlement::Close(closure) => {
                self.close_milestone_by_itself(milestone, closure, (actor, session), at_ms)
                    .await?;

                None
            }
            Settlement::FileCheck => Some(self.file_check(&found, owner, at_ms).await?),
            Settlement::LeaveOpen => None,
        };

        Ok(Some(EmptiedMilestone {
            check,
            milestone: self.milestone(milestone).await?,
        }))
    }

    /// Files the closing check of `milestone` as the project's owner, `owner`,
    /// at `at_ms` and returns its number.
    async fn file_check(
        &mut self,
        milestone: &Milestone,
        owner: u64,
        at_ms: u64,
    ) -> Result<u64, SyncError> {
        let owner = self.holder_or_owner(None, owner).await?;
        let task = closing_check::new_task(milestone, owner, at_ms);

        self.insert_task(&task).await
    }

    /// Files the closing check that milestone `number` misses, as the project's
    /// owner, `owner`, when [`EmptyMilestone::check_at_ms`] came by `now_ms`,
    /// and returns its number.
    pub(crate) async fn file_missing_check(
        &mut self,
        number: u64,
        owner: u64,
        now_ms: u64,
    ) -> Result<Option<u64>, SyncError> {
        let due = record::empty_milestones(&mut self.transaction, Some(self.project))
            .await?
            .into_iter()
            .map(|(_, empty)| empty)
            .filter(|empty| empty.number == number)
            .filter_map(|empty| empty.check_at_ms())
            .any(|at_ms| at_ms <= now_ms);
        if !due {
            return Ok(None);
        }
        let milestone = self.milestone(number).await?;

        Ok(Some(self.file_check(&milestone, owner, now_ms).await?))
    }

    /// Closes milestone `number` as `closure` says at `at_ms`, appending its
    /// event as `actor` with the session label, and queues the owner's
    /// notice.
    async fn close_milestone_by_itself(
        &mut self,
        number: u64,
        closure: AutomaticClosure,
        (actor, session): (&Account, Option<String>),
        at_ms: u64,
    ) -> Result<(), SyncError> {
        self.store_milestone_status(
            number,
            closure.status,
            Some(at_ms),
            closure.criteria_confirmed,
        )
        .await?;
        let key = ClosureKey {
            closed_at_ms: at_ms,
            milestone: number,
        };
        self.insert_closure(&Notice::new(key, at_ms, at_ms)).await?;
        self.append(
            Subject::milestone(number),
            closure.kind,
            actor,
            session,
            Some(milestone::AUTOMATIC_CLOSE_BODY.to_owned()),
            at_ms,
        )
        .await?;

        Ok(())
    }

    /// Returns how many ideas the project took from `from_ms` up to, not
    /// including, `to_ms`.
    pub(crate) async fn ideas_between(
        &mut self,
        from_ms: u64,
        to_ms: u64,
    ) -> Result<usize, SyncError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM ideas WHERE project_id = $1 AND submitted_at_ms >= $2 AND \
             submitted_at_ms < $3",
        )
        .bind(self.project)
        .bind(bound(from_ms))
        .bind(bound(to_ms))
        .fetch_one(&mut *self.transaction)
        .await?;

        Ok(usize::try_from(count).unwrap_or(usize::MAX))
    }

    /// Inserts `idea`, which is new.
    pub(crate) async fn insert_idea(&mut self, idea: &Idea) -> Result<(), SyncError> {
        sqlx::query(
            "INSERT INTO ideas (project_id, id, submitter, text, state, submitted_at_ms, \
             updated_at_ms) VALUES ($1, $2, $3, $4, $5, $6, $6)",
        )
        .bind(self.project)
        .bind(&idea.id)
        .bind(&idea.submitter)
        .bind(&idea.text)
        .bind(idea.state.as_str())
        .bind(bound(idea.submitted_at_ms))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Returns the idea `id`, locking its row `FOR UPDATE`, if the project
    /// has it.
    pub(crate) async fn find_idea(&mut self, id: &IdeaId) -> Result<Option<Idea>, SyncError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            record::idea_columns!(),
            " FROM ideas i JOIN projects p ON p.id = i.project_id WHERE i.project_id = $1 AND \
             i.id = $2 FOR UPDATE OF i"
        ))
        .bind(self.project)
        .bind(id.as_str())
        .fetch_optional(&mut *self.transaction)
        .await?;

        row.as_ref().map(record::idea_of).transpose()
    }

    /// Returns the project's oldest `submitted` idea, locking its row
    /// `FOR UPDATE`, if one waits.
    pub(crate) async fn next_idea(&mut self) -> Result<Option<Idea>, SyncError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            record::idea_columns!(),
            " FROM ideas i JOIN projects p ON p.id = i.project_id WHERE i.project_id = $1 AND \
             i.state = 'submitted' ORDER BY i.submitted_at_ms, i.id LIMIT 1 FOR UPDATE OF i"
        ))
        .bind(self.project)
        .fetch_optional(&mut *self.transaction)
        .await?;

        row.as_ref().map(record::idea_of).transpose()
    }

    /// Returns whether the run that took the idea `id` took it at `run_ms`,
    /// which is never before the idea was submitted: a run that a recovery
    /// ended, and another run replaced, did not.
    pub(crate) async fn runs_since(&mut self, id: &IdeaId, run_ms: u64) -> Result<bool, SyncError> {
        let since: Option<bool> = sqlx::query_scalar(
            "SELECT updated_at_ms = GREATEST($3, submitted_at_ms) FROM ideas WHERE project_id = \
             $1 AND id = $2",
        )
        .bind(self.project)
        .bind(id.as_str())
        .bind(bound(run_ms))
        .fetch_optional(&mut *self.transaction)
        .await?;

        Ok(since.unwrap_or(false))
    }

    /// Counts a run that took the idea `id`.
    pub(crate) async fn count_run(&mut self, id: &str) -> Result<(), SyncError> {
        sqlx::query("UPDATE ideas SET attempts = attempts + 1 WHERE project_id = $1 AND id = $2")
            .bind(self.project)
            .bind(id)
            .execute(&mut *self.transaction)
            .await?;

        Ok(())
    }

    /// Returns the project's oldest `planning` idea whose `planning` began
    /// at `due_ms` or before, with how many runs took it, locking its row
    /// `FOR UPDATE`, if one lapsed.
    pub(crate) async fn lapsed_idea(
        &mut self,
        due_ms: i64,
    ) -> Result<Option<(Idea, u32)>, SyncError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            record::idea_columns!(),
            ", i.attempts FROM ideas i JOIN projects p ON p.id = i.project_id WHERE i.project_id \
             = $1 AND i.state = 'planning' AND i.updated_at_ms <= $2 ORDER BY i.updated_at_ms, \
             i.id LIMIT 1 FOR UPDATE OF i"
        ))
        .bind(self.project)
        .bind(due_ms)
        .fetch_optional(&mut *self.transaction)
        .await?;

        row.map(|row| {
            let attempts: i32 = record::column(&row, "attempts")?;

            Ok((record::idea_of(&row)?, attempts.cast_unsigned()))
        })
        .transpose()
    }

    /// Stores what `idea` changed: its state, failure, and proposal, and
    /// when, which is never before it was submitted.
    pub(crate) async fn store_idea(&mut self, idea: &Idea, at_ms: u64) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE ideas SET state = $3, failure = $4, proposal = $5, updated_at_ms = \
             GREATEST($6, submitted_at_ms) WHERE project_id = $1 AND id = $2",
        )
        .bind(self.project)
        .bind(&idea.id)
        .bind(idea.state.as_str())
        .bind(&idea.failure)
        .bind(idea.proposal.as_ref().map(Json))
        .bind(bound(at_ms))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Deletes the member row of the account `github_id`.
    pub(crate) async fn delete_member(&mut self, github_id: u64) -> Result<(), SyncError> {
        sqlx::query("DELETE FROM project_members WHERE project_id = $1 AND github_id = $2")
            .bind(self.project)
            .bind(bound(github_id))
            .execute(&mut *self.transaction)
            .await?;

        Ok(())
    }

    /// Returns the project this change holds the lock of.
    pub(crate) async fn project(&mut self) -> Result<Project, SyncError> {
        let row = sqlx::query(
            "SELECT key, name, repositories, created_at_ms, owner_github_id, \
             created_by_github_id, agents_decide FROM projects WHERE id = $1",
        )
        .bind(self.project)
        .fetch_one(&mut *self.transaction)
        .await?;

        record::project_of(&row)
    }

    /// Returns task `number` with its live claim.
    ///
    /// # Errors
    ///
    /// Refuses with `TaskNotFound`.
    pub(crate) async fn entry(&mut self, number: u64) -> Result<TaskEntry, SyncError> {
        self.find_entry(number)
            .await?
            .ok_or(SyncError::Refused(Refusal::TaskNotFound(number)))
    }

    /// Returns task `number` with its live claim, if the project has it.
    pub(crate) async fn find_entry(&mut self, number: u64) -> Result<Option<TaskEntry>, SyncError> {
        record::entry(&mut self.transaction, self.project, number).await
    }

    /// Returns the project's open tasks with their live claims, by number.
    pub(crate) async fn open_entries(&mut self) -> Result<Vec<TaskEntry>, SyncError> {
        record::open_entries(&mut self.transaction, self.project).await
    }

    /// Returns the open tasks a session holds, each with its claim and its
    /// latest link, by number.
    pub(crate) async fn held_entries(&mut self) -> Result<Vec<TaskEntry>, SyncError> {
        let mut held = record::held_entries(&mut self.transaction, self.project).await?;
        record::attach_latest_links(&mut self.transaction, self.project, &mut held).await?;

        Ok(held)
    }

    /// Returns what the open ones of `entries` wait on.
    pub(crate) async fn unmet(
        &mut self,
        entries: &[TaskEntry],
    ) -> Result<BTreeMap<u64, Unmet>, SyncError> {
        record::unmet(&mut self.transaction, self.project, entries).await
    }

    /// Returns every milestone of the project, by number.
    pub(crate) async fn milestones(&mut self) -> Result<Vec<Milestone>, SyncError> {
        record::milestones(&mut self.transaction, self.project).await
    }

    /// Returns milestone `number`, if the project has it.
    pub(crate) async fn find_milestone(
        &mut self,
        number: u64,
    ) -> Result<Option<Milestone>, SyncError> {
        let found = record::milestone(&mut self.transaction, self.project, number).await?;

        Ok(found.map(|(_, milestone)| milestone))
    }

    /// Returns milestone `number`.
    ///
    /// # Errors
    ///
    /// Refuses with `MilestoneNotFound`.
    pub(crate) async fn milestone(&mut self, number: u64) -> Result<Milestone, SyncError> {
        self.find_milestone(number)
            .await?
            .ok_or(SyncError::Refused(Refusal::MilestoneNotFound(number)))
    }

    /// Stores `milestone` as the project's next milestone, open, with the
    /// dependencies [`milestone::plan_new_dependencies`] decides and the
    /// position [`milestone::plan_creation_position`] decides, appending
    /// `milestone_created` (and `milestone_moved` when placed), and returns
    /// its number.
    ///
    /// # Errors
    ///
    /// Refuses with `Invalid` naming `depends_on`, `before`, or `after`.
    pub(crate) async fn insert_milestone(
        &mut self,
        milestone: &NewMilestone,
    ) -> Result<u64, SyncError> {
        let number = self.next_milestone;
        let existing = self.milestones().await?;
        let depends_on =
            milestone::plan_new_dependencies(number, &milestone.depends_on, |other| {
                existing
                    .iter()
                    .find(|found| found.number == other)
                    .map(|found| found.status)
            })?;
        let position = milestone::plan_creation_position(milestone.placement, &existing)?;
        if milestone.placement.is_some() {
            sqlx::query(
                "UPDATE milestones SET position = position + 1 WHERE project_id = $1 AND position \
                 >= $2",
            )
            .bind(self.project)
            .bind(position.cast_signed())
            .execute(&mut *self.transaction)
            .await?;
        }
        sqlx::query(
            "INSERT INTO milestones (project_id, number, position, title, goal, \
             acceptance_criteria, status, created_by, created_at_ms, updated_at_ms) VALUES ($1, \
             $2, $8, $3, $4, $7, 'open', $5, $6, $6)",
        )
        .bind(self.project)
        .bind(number.cast_signed())
        .bind(&milestone.draft.title)
        .bind(&milestone.draft.goal)
        .bind(&milestone.creator.github_login)
        .bind(milestone.at_ms.cast_signed())
        .bind(&milestone.draft.acceptance_criteria)
        .bind(position.cast_signed())
        .execute(&mut *self.transaction)
        .await?;
        self.next_milestone += 1;
        for target in depends_on {
            self.insert_milestone_dependency(number, target, milestone.at_ms)
                .await?;
        }
        self.append(
            Subject::milestone(number),
            EventKind::MilestoneCreated,
            &milestone.creator,
            None,
            None,
            milestone.at_ms,
        )
        .await?;
        if let Some(place) = milestone.placement {
            self.append(
                Subject::milestone(number),
                EventKind::MilestoneMoved,
                &milestone.creator,
                None,
                Some(place.created_event_body()),
                milestone.at_ms,
            )
            .await?;
        }

        Ok(number)
    }

    /// Stores `text` as milestone `number`'s title, goal, and acceptance
    /// criteria.
    pub(crate) async fn store_milestone_text(
        &mut self,
        number: u64,
        text: &MilestoneText,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE milestones SET title = $3, goal = $4, acceptance_criteria = $5 WHERE \
             project_id = $1 AND number = $2",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(&text.title)
        .bind(&text.goal)
        .bind(&text.acceptance_criteria)
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Moves open milestone `number` according to `placement` when
    /// [`milestone::plan_move`] returns `Some(plan)`, shifting the affected
    /// range in one `UPDATE` and appending `milestone_moved`, or appending
    /// nothing on a no-op.
    pub(crate) async fn move_milestone(
        &mut self,
        number: u64,
        placement: Placement,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Milestone, SyncError> {
        let existing = self.milestones().await?;
        if let Some(plan) = milestone::plan_move(number, placement, &existing)? {
            let (low, high, delta): (u64, u64, i64) = if plan.to < plan.from {
                (plan.to, plan.from, 1)
            } else {
                (plan.from, plan.to, -1)
            };
            sqlx::query(
                "UPDATE milestones SET position = CASE WHEN number = $2 THEN $3 ELSE position + \
                 $6 END WHERE project_id = $1 AND position BETWEEN $4 AND $5",
            )
            .bind(self.project)
            .bind(bound(number))
            .bind(bound(plan.to))
            .bind(bound(low))
            .bind(bound(high))
            .bind(delta)
            .execute(&mut *self.transaction)
            .await?;
            self.append(
                Subject::milestone(number),
                EventKind::MilestoneMoved,
                actor,
                session,
                Some(plan.event_body(placement)),
                at_ms,
            )
            .await?;
        }

        self.milestone(number).await
    }

    /// Stores milestone `number` as `status`, closed at `closed_at_ms` or
    /// open when that is `None`, with its criteria `confirmed`, which only a
    /// done milestone may be, as its named check requires.
    pub(crate) async fn store_milestone_status(
        &mut self,
        number: u64,
        status: MilestoneStatus,
        closed_at_ms: Option<u64>,
        confirmed: bool,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE milestones SET status = $3, closed_at_ms = $4, criteria_confirmed = $5 WHERE \
             project_id = $1 AND number = $2",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(status.as_str())
        .bind(closed_at_ms.map(u64::cast_signed))
        .bind(confirmed)
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Opens closed milestone `number` again and appends `milestone_reopened`
    /// with `body`, as `actor` with the session label at `at_ms`.
    pub(crate) async fn reopen(
        &mut self,
        number: u64,
        (actor, session): (&Account, Option<String>),
        body: Option<String>,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        self.store_milestone_status(number, MilestoneStatus::Open, None, false)
            .await?;
        self.append(
            Subject::milestone(number),
            EventKind::MilestoneReopened,
            actor,
            session,
            body,
            at_ms,
        )
        .await?;

        Ok(())
    }

    /// Files task `number` under milestone `milestone`.
    pub(crate) async fn store_task_milestone(
        &mut self,
        number: u64,
        milestone: u64,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE tasks SET milestone_id = (SELECT id FROM milestones WHERE project_id = $1 AND \
             number = $3) WHERE project_id = $1 AND number = $2",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(bound(milestone))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Returns the number the project's next task takes.
    pub(crate) fn next_number(&self) -> u64 {
        self.next_number
    }

    /// Returns the numbers task `number` depends on, ascending.
    pub(crate) async fn dependencies(&mut self, number: u64) -> Result<Vec<u64>, SyncError> {
        record::dependencies(&mut self.transaction, self.project, number).await
    }

    /// Returns the tasks task `number` depends on, ascending by number.
    pub(crate) async fn dependency_entries(
        &mut self,
        number: u64,
    ) -> Result<Vec<TaskEntry>, SyncError> {
        record::dependency_entries(&mut self.transaction, self.project, number).await
    }

    /// Returns what each of `numbers` that names a task of the project is
    /// stored as.
    pub(crate) async fn statuses(
        &mut self,
        numbers: &[u64],
    ) -> Result<HashMap<u64, TaskStatus>, SyncError> {
        let bounds: Vec<i64> = numbers.iter().copied().map(bound).collect();
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT number, status FROM tasks WHERE project_id = $1 AND number = ANY($2)",
        )
        .bind(self.project)
        .bind(bounds)
        .fetch_all(&mut *self.transaction)
        .await?;

        rows.into_iter()
            .map(|(number, status)| Ok((number.cast_unsigned(), record::status_of(&status)?)))
            .collect()
    }

    /// Returns the dependencies of every open task that `targets` reach by
    /// following the dependencies of open tasks: every edge a cycle search
    /// from them follows, and no other. `UNION` visits each task once, so
    /// the read ends on dependencies that already hold a cycle. It reads
    /// under the project's lock, so a change that adds the other half of a
    /// cycle waits for this one.
    pub(crate) async fn open_edges_from(
        &mut self,
        targets: &[u64],
    ) -> Result<Vec<Edge>, SyncError> {
        let bounds: Vec<i64> = targets.iter().copied().map(bound).collect();
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "WITH RECURSIVE reached (number) AS (SELECT unnest($2::bigint[]) UNION SELECT \
             d.depends_on FROM reached r JOIN tasks t ON t.project_id = $1 AND t.number = \
             r.number AND t.status = 'open' JOIN task_dependencies d ON d.project_id = $1 AND \
             d.task_number = r.number) SELECT d.task_number, d.depends_on FROM reached r JOIN \
             tasks t ON t.project_id = $1 AND t.number = r.number AND t.status = 'open' JOIN \
             task_dependencies d ON d.project_id = $1 AND d.task_number = r.number",
        )
        .bind(self.project)
        .bind(bounds)
        .fetch_all(&mut *self.transaction)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(task, depends_on)| Edge {
                depends_on: depends_on.cast_unsigned(),
                task: task.cast_unsigned(),
            })
            .collect())
    }

    /// Stores `title` and `brief` as task `number`'s, dropping its vector.
    pub(crate) async fn set_text(
        &mut self,
        number: u64,
        title: &str,
        brief: &str,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE tasks SET title = $3, brief = $4, embedding = NULL, embedding_model = NULL \
             WHERE project_id = $1 AND number = $2",
        )
        .bind(self.project)
        .bind(number.cast_signed())
        .bind(title)
        .bind(brief)
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Stores `criteria` as task `number`'s acceptance criteria, dropping its
    /// vector.
    pub(crate) async fn set_criteria(
        &mut self,
        number: u64,
        criteria: &[String],
    ) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE tasks SET acceptance_criteria = $3, embedding = NULL, embedding_model = NULL \
             WHERE project_id = $1 AND number = $2",
        )
        .bind(self.project)
        .bind(number.cast_signed())
        .bind(criteria)
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Stores `forecast` as task `number`'s forecast, which `set_at_ms` of it
    /// says was set then, and keeps its recorded input.
    pub(crate) async fn set_human_input(
        &mut self,
        number: u64,
        forecast: &HumanInput,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE tasks SET human_input_level = $3, human_input_kind = $4, human_input_when = \
             $5, human_input_what = $6, human_input_topic = $8, human_input_set_at_ms = $7 WHERE \
             project_id = $1 AND number = $2",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(forecast.level.as_str())
        .bind(forecast.kind.map(Kind::as_str))
        .bind(forecast.when.map(When::as_str))
        .bind(forecast.what.as_deref())
        .bind(bound(forecast.set_at_ms))
        .bind(forecast.topic.map(Topic::as_str))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Stores `recorded` as task `number`'s recorded input, replacing the one
    /// before, with the topic of the decision that gave it, if one did.
    pub(crate) async fn set_recorded_input(
        &mut self,
        number: u64,
        recorded: &HumanInputRecorded,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE tasks SET human_input_text = $3, human_input_by = $4, human_input_at_ms = $5, \
             human_input_decision = $6 WHERE project_id = $1 AND number = $2",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(&recorded.text)
        .bind(&recorded.by)
        .bind(bound(recorded.at_ms))
        .bind(recorded.topic.map(Topic::as_str))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Clears task `number`'s recorded input.
    pub(crate) async fn clear_recorded_input(&mut self, number: u64) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE tasks SET human_input_text = NULL, human_input_by = NULL, human_input_at_ms = \
             NULL, human_input_decision = NULL WHERE project_id = $1 AND number = $2",
        )
        .bind(self.project)
        .bind(bound(number))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Answers task `number`, whose forecast and recorded input are the ones
    /// given, from the project's standing decision of the forecast's topic
    /// when it [`standing::matches`] them and no recorded decision settles
    /// it, recording it at `at_ms`.
    pub(crate) async fn answer_from_decision(
        &mut self,
        number: u64,
        (forecast, recorded): (Option<&HumanInput>, Option<&HumanInputRecorded>),
        at_ms: u64,
    ) -> Result<(), SyncError> {
        let Some(topic) = forecast.and_then(|forecast| forecast.topic) else {
            return Ok(());
        };
        let Some(decision) = self.decision(topic).await? else {
            return Ok(());
        };
        if standing::matches(&decision, forecast, recorded)
            && self.settling(number).await?.is_none()
        {
            self.record_decision(number, &decision, at_ms).await?;
        }

        Ok(())
    }

    /// Records the answer of `decision` as task `number`'s input and appends
    /// the `human_input_recorded` that says so, by the decision's setter.
    pub(crate) async fn record_decision(
        &mut self,
        number: u64,
        decision: &StandingDecision,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        let recording = standing::recording(decision);
        self.set_recorded_input(number, &recording.recorded).await?;
        self.append_by(
            Subject::task(number),
            EventKind::HumanInputRecorded,
            (&decision.set_by, None),
            Some(recording.body),
            at_ms,
        )
        .await?;

        Ok(())
    }

    /// Records `decision`, which the project has just come to keep, on every
    /// open task it [`standing::answers`]: the tasks it matches and those
    /// whose answer it gave before, by ascending number.
    pub(crate) async fn answer_open_tasks(
        &mut self,
        decision: &StandingDecision,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        for entry in self.open_entries().await? {
            let task = &entry.task;
            if task.decided_seq.is_none()
                && standing::answers(
                    decision,
                    task.human_input.as_ref(),
                    task.human_input_recorded.as_ref(),
                )
            {
                self.record_decision(task.number, decision, at_ms).await?;
            }
        }

        Ok(())
    }

    /// Withdraws the answer of the decision of `topic`, which the project has
    /// just revoked as `actor`, from every open task that holds it, by
    /// ascending number.
    pub(crate) async fn withdraw_decision_answers(
        &mut self,
        topic: Topic,
        actor: &Account,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        for entry in self.open_entries().await? {
            let task = &entry.task;
            if standing::owns(topic, task.human_input_recorded.as_ref()) {
                self.withdraw_answer(task.number, topic, (actor, None), at_ms)
                    .await?;
            }
        }

        Ok(())
    }

    /// Withdraws the answer of the decision of `topic` from task `number` as
    /// `actor`, whose session is labeled `session`.
    pub(crate) async fn withdraw_answer(
        &mut self,
        number: u64,
        topic: Topic,
        (actor, session): (&Account, Option<String>),
        at_ms: u64,
    ) -> Result<(), SyncError> {
        self.clear_recorded_input(number).await?;
        self.append(
            Subject::task(number),
            EventKind::HumanInputWithdrawn,
            actor,
            session,
            Some(standing::withdrawal_body(topic)),
            at_ms,
        )
        .await?;

        Ok(())
    }

    /// Stores task `number` as of the kind `change` names, found where it
    /// says.
    pub(crate) async fn set_kind(
        &mut self,
        number: u64,
        change: &KindChange,
    ) -> Result<(), SyncError> {
        let found = change.found_in.as_ref();
        sqlx::query(
            "UPDATE tasks SET kind = $3, found_in_target = $4, found_in_label = $5 WHERE \
             project_id = $1 AND number = $2",
        )
        .bind(self.project)
        .bind(number.cast_signed())
        .bind(change.kind.as_str())
        .bind(found.map(|found| found.target.as_str()))
        .bind(found.and_then(|found| found.label.as_deref()))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Stores `spike` as the experiment of spike `number`.
    pub(crate) async fn set_spike(&mut self, number: u64, spike: &Spike) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE tasks SET spike_hypothesis = $3, spike_signal = $4, spike_time_box_hours = \
             $5, spike_out_of_scope = $6 WHERE project_id = $1 AND number = $2",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(&spike.hypothesis)
        .bind(&spike.signal)
        .bind(bound(spike.time_box_hours))
        .bind(&spike.out_of_scope)
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Files the repository of each of `tasks`, the tasks of one creation,
    /// against the project's list by [`repository::file`]; a refusal of the
    /// task at a position counted from 1 names it when `positions` is set.
    pub(crate) async fn file_repositories<'task>(
        &mut self,
        tasks: impl IntoIterator<Item = &'task mut NewTask>,
        positions: bool,
    ) -> Result<(), SyncError> {
        let listed = self.project().await?.repositories;
        for (task, position) in tasks.into_iter().zip(1..) {
            task.repository =
                repository::file(&listed, task.repository.as_deref()).map_err(|refusal| {
                    if positions {
                        refusal.at(position)
                    } else {
                        refusal
                    }
                })?;
        }

        Ok(())
    }

    /// Makes task `number` name `repository` instead of `was` as `actor`
    /// with the `session` label at `at_ms`, appending
    /// `task_repository_set`.
    pub(crate) async fn name_repository(
        &mut self,
        number: u64,
        (repository, was): (&str, Option<&str>),
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        sqlx::query("UPDATE tasks SET repository = $3 WHERE project_id = $1 AND number = $2")
            .bind(self.project)
            .bind(bound(number))
            .bind(repository)
            .execute(&mut *self.transaction)
            .await?;
        self.append(
            Subject::task(number),
            EventKind::TaskRepositorySet,
            actor,
            session,
            Some(repository::set_body(repository, was)),
            at_ms,
        )
        .await?;

        Ok(())
    }

    /// Returns the open tasks that name a repository, each by number with
    /// the repository it names, by number.
    pub(crate) async fn open_repositories(&mut self) -> Result<Vec<(u64, String)>, SyncError> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT number, repository FROM tasks WHERE project_id = $1 AND status = 'open' AND \
             repository IS NOT NULL ORDER BY number",
        )
        .bind(self.project)
        .fetch_all(&mut *self.transaction)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(number, repository)| (number.cast_unsigned(), repository))
            .collect())
    }

    /// Stores `repositories` as the project's list, in order.
    pub(crate) async fn store_repositories(
        &mut self,
        repositories: &[String],
    ) -> Result<(), SyncError> {
        sqlx::query("UPDATE projects SET repositories = $2 WHERE id = $1")
            .bind(self.project)
            .bind(repositories)
            .execute(&mut *self.transaction)
            .await?;

        Ok(())
    }

    /// Returns the project's review schedules, ordered by lens.
    pub(crate) async fn review_schedules(&mut self) -> Result<Vec<ReviewSchedule>, SyncError> {
        record::review_schedules(&mut self.transaction, self.project).await
    }

    /// Returns the project's review schedule of `lens`, if it keeps one.
    pub(crate) async fn review_schedule(
        &mut self,
        lens: Lens,
    ) -> Result<Option<ReviewSchedule>, SyncError> {
        record::review_schedule(&mut self.transaction, self.project, lens).await
    }

    /// Stores `kept` as the project's review schedule of its lens, replacing
    /// the one before.
    pub(crate) async fn store_review_schedule(
        &mut self,
        kept: &ReviewSchedule,
    ) -> Result<(), SyncError> {
        let schedule = &kept.schedule;
        sqlx::query(
            "INSERT INTO review_schedules (project_id, lens, enabled, every_days, \
             on_dependency_change, time_box_hours, scope, milestone_id, next_due_at_ms, \
             updated_by, updated_at_ms) VALUES ($1, $2, $3, $4, $5, $6, $7, (SELECT id FROM \
             milestones WHERE project_id = $1 AND number = $8), $9, $10, $11) ON CONFLICT \
             (project_id, lens) DO UPDATE SET enabled = EXCLUDED.enabled, every_days = \
             EXCLUDED.every_days, on_dependency_change = EXCLUDED.on_dependency_change, \
             time_box_hours = EXCLUDED.time_box_hours, scope = EXCLUDED.scope, milestone_id = \
             EXCLUDED.milestone_id, next_due_at_ms = EXCLUDED.next_due_at_ms, updated_by = \
             EXCLUDED.updated_by, updated_at_ms = EXCLUDED.updated_at_ms",
        )
        .bind(self.project)
        .bind(schedule.lens.as_str())
        .bind(schedule.enabled)
        .bind(bound(schedule.every_days))
        .bind(schedule.on_dependency_change)
        .bind(bound(schedule.time_box_hours))
        .bind(&schedule.scope)
        .bind(bound(schedule.milestone))
        .bind(schedule.next_due_at_ms.map(bound))
        .bind(&kept.updated_by)
        .bind(bound(kept.updated_at_ms))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Deletes the project's review schedule of `lens`.
    pub(crate) async fn delete_review_schedule(&mut self, lens: Lens) -> Result<(), SyncError> {
        sqlx::query("DELETE FROM review_schedules WHERE project_id = $1 AND lens = $2")
            .bind(self.project)
            .bind(lens.as_str())
            .execute(&mut *self.transaction)
            .await?;

        Ok(())
    }

    /// Returns whether an enabled review schedule of the project names
    /// milestone `number` as its home, which Sync never closes by itself.
    async fn is_review_home(&mut self, number: u64) -> Result<bool, SyncError> {
        let home: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM review_schedules rs JOIN milestones m ON m.project_id = \
             rs.project_id AND m.id = rs.milestone_id WHERE rs.project_id = $1 AND m.number = $2 \
             AND rs.enabled)",
        )
        .bind(self.project)
        .bind(bound(number))
        .fetch_one(&mut *self.transaction)
        .await?;

        Ok(home)
    }

    /// Returns the number of the open review of `lens`, if one is open.
    pub(crate) async fn open_review(&mut self, lens: Lens) -> Result<Option<u64>, SyncError> {
        let open: Option<i64> = sqlx::query_scalar(
            "SELECT number FROM tasks WHERE project_id = $1 AND kind = 'review' AND review_lens = \
             $2 AND status = 'open' ORDER BY number LIMIT 1",
        )
        .bind(self.project)
        .bind(lens.as_str())
        .fetch_optional(&mut *self.transaction)
        .await?;

        Ok(open.map(i64::cast_unsigned))
    }

    /// Returns the tasks that the findings of the lens's records name and
    /// that are still open.
    pub(crate) async fn lens_open_tasks(&mut self, lens: Lens) -> Result<BTreeSet<u64>, SyncError> {
        Ok(
            record::open_review_tasks(&mut self.transaction, self.project)
                .await?
                .into_iter()
                .filter(|(of, _)| *of == lens)
                .map(|(_, task)| task)
                .collect(),
        )
    }

    /// Stores `review` as the project's next record, with its findings, in
    /// the order of its findings.
    pub(crate) async fn insert_review_record(
        &mut self,
        review: &ReviewRecord,
    ) -> Result<(), SyncError> {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO review_records (project_id, id, lens, task_number, at_ms, clean, \
             commits, still_open, board) SELECT $1, COALESCE(max(id), 0) + 1, $2, $3, $4, $5, $6, \
             $7, $8 FROM review_records WHERE project_id = $1 RETURNING id",
        )
        .bind(self.project)
        .bind(review.lens.as_str())
        .bind(review.task.map(u64::cast_signed))
        .bind(review.at_ms.cast_signed())
        .bind(review.clean)
        .bind(Json(&review.commits))
        .bind(Json(&review.still_open))
        .bind(review.board.as_ref().map(Json))
        .fetch_one(&mut *self.transaction)
        .await?;
        for (position, finding) in (0_i64..).zip(&review.findings) {
            sqlx::query(
                "INSERT INTO review_findings (project_id, record_id, position, severity, title, \
                 outcome, task_number) VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(self.project)
            .bind(id)
            .bind(position)
            .bind(finding.severity.as_str())
            .bind(&finding.title)
            .bind(finding.outcome.as_str())
            .bind(finding.outcome.task().cast_signed())
            .execute(&mut *self.transaction)
            .await?;
        }

        Ok(())
    }

    /// Returns what task `number` is stored as, if the project has it.
    pub(crate) async fn task_status(
        &mut self,
        number: u64,
    ) -> Result<Option<TaskStatus>, SyncError> {
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM tasks WHERE project_id = $1 AND number = $2")
                .bind(self.project)
                .bind(bound(number))
                .fetch_optional(&mut *self.transaction)
                .await?;

        status.map(|status| record::status_of(&status)).transpose()
    }

    /// Returns the project's standing decision of `topic`, if it keeps one.
    pub(crate) async fn decision(
        &mut self,
        topic: Topic,
    ) -> Result<Option<StandingDecision>, SyncError> {
        let row = sqlx::query(concat!(
            "SELECT ",
            decision_columns!(),
            " FROM standing_decisions WHERE project_id = $1 AND topic = $2"
        ))
        .bind(self.project)
        .bind(topic.as_str())
        .fetch_optional(&mut *self.transaction)
        .await?;

        row.as_ref().map(record::decision_of).transpose()
    }

    /// Stores `decision` as the project's standing decision of its topic,
    /// replacing the one before.
    pub(crate) async fn store_decision(
        &mut self,
        decision: &StandingDecision,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "INSERT INTO standing_decisions (project_id, topic, text, set_by, set_at_ms) VALUES \
             ($1, $2, $3, $4, $5) ON CONFLICT (project_id, topic) DO UPDATE SET text = \
             EXCLUDED.text, set_by = EXCLUDED.set_by, set_at_ms = EXCLUDED.set_at_ms",
        )
        .bind(self.project)
        .bind(decision.topic.as_str())
        .bind(&decision.text)
        .bind(&decision.set_by)
        .bind(bound(decision.set_at_ms))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Deletes the project's standing decision of `topic`.
    pub(crate) async fn delete_decision(&mut self, topic: Topic) -> Result<(), SyncError> {
        sqlx::query("DELETE FROM standing_decisions WHERE project_id = $1 AND topic = $2")
            .bind(self.project)
            .bind(topic.as_str())
            .execute(&mut *self.transaction)
            .await?;

        Ok(())
    }

    /// Returns the recorded decision that settles task `number`'s forecast, if
    /// one does.
    pub(crate) async fn settling(&mut self, number: u64) -> Result<Option<u64>, SyncError> {
        Ok(self.entry(number).await?.task.decided_seq)
    }

    /// Ends the recorded decision that settled task `number`'s forecast, if
    /// one did, by the event `ended_seq` that answers it anew or opens it
    /// again.
    pub(crate) async fn end_settling(
        &mut self,
        number: u64,
        ended_seq: u64,
    ) -> Result<(), SyncError> {
        if let Some(settled) = self.settling(number).await? {
            decided::end(&mut self.transaction, self.project, settled, ended_seq).await?;
            decided::settle(&mut self.transaction, self.project, number, None).await?;
        }

        Ok(())
    }

    /// Records a person's `answer` to task `number` as the member `member`, as
    /// [`crate::store::Store::record_human_input`] describes.
    pub(crate) async fn record_answer(
        &mut self,
        (member, number): (u64, u64),
        answer: &PersonAnswer,
        actor: &Account,
        at_ms: u64,
    ) -> Result<AnswerRecorded, SyncError> {
        let task = self.entry(number).await?.task;
        let records = self.decisions_about(number).await?;
        let planned = decision_change::plan(&task, answer, &records, (member, self.role))?;
        let recorded = self
            .keep_decision(
                (Subject::task(number), EventKind::HumanInputRecorded),
                planned.decision,
                (actor, answer.session.clone()),
                at_ms,
            )
            .await?;
        if planned.answers_forecast {
            self.end_settling(number, recorded.seq).await?;
            self.set_recorded_input(
                number,
                &HumanInputRecorded {
                    at_ms,
                    by: recorded.by_login.clone(),
                    text: recorded.choice.clone(),
                    topic: None,
                },
            )
            .await?;
            // Last, since the table lets a person's decision settle a forecast
            // only beside the recorded input.
            decided::settle(
                &mut self.transaction,
                self.project,
                number,
                Some(recorded.seq),
            )
            .await?;
        }
        let mut follow_up = None;
        if let Some(replaced) = &planned.changed {
            decided::end(
                &mut self.transaction,
                self.project,
                replaced.seq,
                recorded.seq,
            )
            .await?;
            let change =
                decision_change::change_by(&self.decisions_about(number).await?, recorded.seq);
            if let Some(change) = change.filter(|_| task.status == TaskStatus::Done) {
                follow_up = Some(self.file_follow_up(&task, &change, actor, at_ms).await?);
            }
        }

        Ok(AnswerRecorded {
            answer: recorded,
            changed: planned.changed,
            follow_up,
            task: self.entry(number).await?,
        })
    }

    /// Files the task that makes the work of `task`, which is done, follow
    /// `change`, as `actor`, after opening its milestone again when that is
    /// closed.
    async fn file_follow_up(
        &mut self,
        task: &Task,
        change: &DecisionChange,
        actor: &Account,
        at_ms: u64,
    ) -> Result<FiledFollowUp, SyncError> {
        let milestone = task.milestone;
        let reopened = self.milestone(milestone).await?.status != MilestoneStatus::Open;
        if reopened {
            self.reopen(
                milestone,
                (actor, change.answer.session.clone()),
                Some(decision_change::reopened_body(task.number)),
                at_ms,
            )
            .await?;
        }
        let repositories = self.project().await?.repositories;
        let outdated = decision_change::outdated(change, &self.filed_changes(task.number).await?);
        let filed = decision_change::follow_up(
            task,
            (change, &outdated),
            actor.clone(),
            &repositories,
            at_ms,
        );

        Ok(FiledFollowUp {
            milestone,
            number: self.insert_task(&filed).await?,
            reopened,
        })
    }

    /// Returns the open follow-ups of task `number` that Sync filed for changed
    /// decisions.
    async fn filed_changes(&mut self, number: u64) -> Result<Vec<Filed>, SyncError> {
        let filed: Vec<(i64, i64, i64)> = sqlx::query_as(
            "SELECT e.at_ms, t.number, e.seq FROM tasks t JOIN events e ON e.project_id = \
             t.project_id AND e.task_number = t.number AND e.kind = 'task_created' WHERE \
             t.project_id = $1 AND t.follows_up = $2 AND t.status = 'open' AND e.session = $3",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(decision_change::SESSION)
        .fetch_all(&mut *self.transaction)
        .await?;

        Ok(filed
            .into_iter()
            .map(|(at_ms, number, seq)| Filed {
                at_ms: at_ms.cast_unsigned(),
                number: number.cast_unsigned(),
                seq: seq.cast_unsigned(),
            })
            .collect())
    }

    /// Checks, by [`decision_change::check_followed`], that task `number`
    /// as `finish` ends it follows what a person changed on it.
    pub(crate) async fn check_followed(
        &mut self,
        number: u64,
        finish: &Finish,
    ) -> Result<(), SyncError> {
        let records = self.decisions_about(number).await?;

        Ok(decision_change::check_followed(
            number,
            &records,
            finish.work_follows_change,
        )?)
    }

    /// Returns every decision about task `number`, the ended ones too, the
    /// latest first.
    pub(crate) async fn decisions_about(
        &mut self,
        number: u64,
    ) -> Result<Vec<DecisionRecord>, SyncError> {
        decided::list(
            &mut self.transaction,
            self.project,
            DecisionQuery::about(number),
        )
        .await
    }

    /// Appends the event of `planned`, which `event` gives with its subject,
    /// as `by` at `at_ms`, and stores and returns the decision it names.
    pub(crate) async fn keep_decision(
        &mut self,
        (subject, kind): (Subject, EventKind),
        planned: Planned,
        (actor, session): (&Account, Option<String>),
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError> {
        let body = planned.body();
        let seq = self
            .append(subject, kind, actor, session.clone(), Some(body), at_ms)
            .await?;
        let record = planned.recorded(
            subject.task,
            decision_record::stamp(actor, session, seq, at_ms),
        );
        decided::insert(&mut self.transaction, self.project, &record).await?;

        Ok(record)
    }

    /// Stores task `number` as `blocked`, or as not blocked.
    pub(crate) async fn set_blocked(
        &mut self,
        number: u64,
        blocked: Option<&Blocked>,
    ) -> Result<(), SyncError> {
        let member = blocked.and_then(|blocked| match &blocked.waits_on {
            Wait::Person {
                github_id,
                github_login,
            } => Some((*github_id, github_login.as_str())),
            Wait::Outside | Wait::Date => None,
        });
        sqlx::query(
            "UPDATE tasks SET blocked_reason = $3, blocked_at_ms = $4, blocked_waits_on = $5, \
             blocked_waits_on_github_id = $6, blocked_waits_on_github_login = $7, \
             blocked_check_at_ms = $8 WHERE project_id = $1 AND number = $2",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(blocked.map(|blocked| blocked.reason.as_str()))
        .bind(blocked.map(|blocked| blocked.since_ms.cast_signed()))
        .bind(blocked.map(|blocked| blocked.waits_on.as_str()))
        .bind(member.map(|(github_id, _)| github_id.cast_signed()))
        .bind(member.map(|(_, github_login)| github_login))
        .bind(
            blocked
                .and_then(|blocked| blocked.check_at_ms)
                .map(u64::cast_signed),
        )
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Returns the links of task `number`, in the order they were added.
    pub(crate) async fn links(&mut self, number: u64) -> Result<Vec<TaskLink>, SyncError> {
        record::links(&mut self.transaction, self.project, number).await
    }

    /// Stores `link` of task `number`, added by the event `seq` at `place`
    /// in its call.
    pub(crate) async fn insert_link(
        &mut self,
        number: u64,
        link: &TaskLink,
        seq: u64,
        place: usize,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "INSERT INTO task_links (project_id, task_number, target, label, seq, place) VALUES \
             ($1, $2, $3, $4, $5, $6)",
        )
        .bind(self.project)
        .bind(number.cast_signed())
        .bind(&link.target)
        .bind(link.label.as_deref())
        .bind(seq.cast_signed())
        .bind(i16::try_from(place).unwrap_or(i16::MAX))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Gives the link of task `number` whose target is `link`'s the label
    /// of `link`, keeping its place.
    pub(crate) async fn relabel_link(
        &mut self,
        number: u64,
        link: &TaskLink,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE task_links SET label = $4 WHERE project_id = $1 AND task_number = $2 AND \
             target = $3",
        )
        .bind(self.project)
        .bind(number.cast_signed())
        .bind(&link.target)
        .bind(link.label.as_deref())
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Forgets the link of task `number` whose target is `target`.
    pub(crate) async fn delete_link(&mut self, number: u64, target: &str) -> Result<(), SyncError> {
        sqlx::query(
            "DELETE FROM task_links WHERE project_id = $1 AND task_number = $2 AND target = $3",
        )
        .bind(self.project)
        .bind(number.cast_signed())
        .bind(target)
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Stores that milestone `number` depends on milestone `depends_on` from
    /// `at_ms`.
    pub(crate) async fn insert_milestone_dependency(
        &mut self,
        number: u64,
        depends_on: u64,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "INSERT INTO milestone_dependencies (project_id, milestone_id, depends_on_id, \
             created_at_ms) SELECT $1, m.id, d.id, $4 FROM milestones m JOIN milestones d ON \
             d.project_id = m.project_id AND d.number = $3 WHERE m.project_id = $1 AND m.number = \
             $2",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(bound(depends_on))
        .bind(at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Forgets that milestone `number` depends on milestone `depends_on`.
    pub(crate) async fn delete_milestone_dependency(
        &mut self,
        number: u64,
        depends_on: u64,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "DELETE FROM milestone_dependencies md USING milestones m, milestones d WHERE \
             md.milestone_id = m.id AND md.depends_on_id = d.id AND m.project_id = $1 AND \
             m.number = $2 AND d.project_id = $1 AND d.number = $3",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(bound(depends_on))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Stores that task `number` depends on `depends_on` from `at_ms`.
    pub(crate) async fn insert_dependency(
        &mut self,
        number: u64,
        depends_on: u64,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "INSERT INTO task_dependencies (project_id, task_number, depends_on, created_at_ms) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(self.project)
        .bind(number.cast_signed())
        .bind(depends_on.cast_signed())
        .bind(at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Forgets that task `number` depends on `depends_on`.
    pub(crate) async fn delete_dependency(
        &mut self,
        number: u64,
        depends_on: u64,
    ) -> Result<(), SyncError> {
        sqlx::query(
            "DELETE FROM task_dependencies WHERE project_id = $1 AND task_number = $2 AND \
             depends_on = $3",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(bound(depends_on))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Returns the project's open tasks as [`OpenRow::guarded`] hands them to
    /// the duplicate guard.
    async fn guarded_against(&mut self) -> Result<Vec<OpenRow>, SyncError> {
        let rows: Vec<(i64, String, i64, Option<i64>, String)> = sqlx::query_as(
            "SELECT t.number, t.title, m.number, t.follows_up, t.kind FROM tasks t JOIN \
             milestones m ON m.id = t.milestone_id WHERE t.project_id = $1 AND t.status = 'open'",
        )
        .bind(self.project)
        .fetch_all(&mut *self.transaction)
        .await?;

        rows.into_iter()
            .map(|(number, title, milestone, follows_up, kind)| {
                Ok(OpenRow {
                    follows_up: follows_up.map(i64::cast_unsigned),
                    kind: record::kind_from(&kind)?,
                    milestone: milestone.cast_unsigned(),
                    number: number.cast_unsigned(),
                    title,
                })
            })
            .collect()
    }

    /// Applies the duplicate guard to `task`, which reports the failure of the
    /// finished task `reports`, if any: refuses a `not_duplicates` that names
    /// no task of the project, and while it leaves out an open task that
    /// [`guard::single`] finds.
    pub(crate) async fn guard(
        &mut self,
        task: &NewTask,
        not_duplicates: &[u64],
        reports: Option<u64>,
    ) -> Result<(), SyncError> {
        guard::check_named(not_duplicates, self.next_number)?;
        let open = self.guarded_against().await?;
        let open: Vec<guard::OpenTask<'_>> = open.iter().map(OpenRow::guarded).collect();
        let Some(blocked) = guard::single(&task.guarded(reports), &open) else {
            return Ok(());
        };
        let numbers: Vec<u64> = blocked
            .blocking
            .iter()
            .chain(&blocked.named)
            .copied()
            .collect();
        let entries =
            record::entries_in_order(&mut self.transaction, self.project, &numbers).await?;
        let (blocking, named) = entries
            .iter()
            .map(|entry| entry.to_summary(task.staleness))
            .partition(|summary| blocked.blocking.contains(&summary.number));

        Err(Refusal::PossibleDuplicates { blocking, named }.into())
    }

    /// Returns the tasks that follow up task `number`, by number, each with
    /// what it is stored as: a checkpoint's produced tasks.
    pub(crate) async fn produced(
        &mut self,
        number: u64,
    ) -> Result<Vec<(u64, TaskStatus)>, SyncError> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT number, status FROM tasks WHERE project_id = $1 AND follows_up = $2 ORDER BY \
             number",
        )
        .bind(self.project)
        .bind(bound(number))
        .fetch_all(&mut *self.transaction)
        .await?;

        rows.into_iter()
            .map(|(number, status)| Ok((number.cast_unsigned(), record::status_of(&status)?)))
            .collect()
    }

    /// Returns the project's open tasks with every dependency whose dependent
    /// is open, and the numbers of the open checkpoints. Both grow with the
    /// open tasks, never with the project's history.
    pub(crate) async fn open_graph(&mut self) -> Result<(OpenGraph, BTreeSet<u64>), SyncError> {
        let open: Vec<(i64, String)> = sqlx::query_as(
            "SELECT number, kind FROM tasks WHERE project_id = $1 AND status = 'open'",
        )
        .bind(self.project)
        .fetch_all(&mut *self.transaction)
        .await?;
        let edges: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT d.task_number, d.depends_on FROM task_dependencies d JOIN tasks t ON \
             t.project_id = d.project_id AND t.number = d.task_number AND t.status = 'open' WHERE \
             d.project_id = $1",
        )
        .bind(self.project)
        .fetch_all(&mut *self.transaction)
        .await?;
        let checkpoints = open
            .iter()
            .filter(|(_, kind)| kind == TaskKind::Checkpoint.as_str())
            .map(|(number, _)| number.cast_unsigned())
            .collect();
        let graph = OpenGraph {
            edges: edges
                .into_iter()
                .map(|(task, depends_on)| Edge {
                    depends_on: depends_on.cast_unsigned(),
                    task: task.cast_unsigned(),
                })
                .collect(),
            tasks: open
                .into_iter()
                .map(|(number, _)| number.cast_unsigned())
                .collect(),
        };

        Ok((graph, checkpoints))
    }

    /// Creates the `tasks` of one call, all or none as the transaction
    /// commits, as [`crate::store::Store::create_tasks`] says, and returns
    /// them in order with what their dependencies cost.
    pub(crate) async fn insert_planned(
        &mut self,
        tasks: &mut [PlannedTask],
    ) -> Result<Costed<Vec<TaskEntry>>, SyncError> {
        self.file_repositories(tasks.iter_mut().map(|planned| &mut planned.task), true)
            .await?;
        let (dependencies, costs) = self.check_call(tasks).await?;
        let mut entries = Vec::with_capacity(tasks.len());
        for (planned, depends_on) in tasks.iter().zip(dependencies) {
            let number = self.insert_task(&planned.task).await?;
            for other in depends_on {
                self.insert_dependency(number, other, planned.task.staleness.now_ms)
                    .await?;
            }
            entries.push(self.entry(number).await?);
        }

        Ok(Costed {
            costs,
            value: entries,
        })
    }

    /// Checks every task of one `create_tasks` call as
    /// [`crate::store::Store::create_tasks`] says, before any is created,
    /// and returns each one's dependencies and what they cost. The open
    /// titles are read once.
    pub(crate) async fn check_call(
        &mut self,
        tasks: &[PlannedTask],
    ) -> Result<(Vec<Vec<u64>>, Vec<Cost>), SyncError> {
        let Some(staleness) = tasks.first().map(|planned| planned.task.staleness) else {
            return Ok((Vec::new(), Vec::new()));
        };
        let mut reports = Vec::with_capacity(tasks.len());
        for (planned, position) in tasks.iter().zip(1..) {
            let task = &planned.task;
            let number = task.draft.milestone;
            let found = self.find_milestone(number).await?;
            milestone::check_filing(number, found.as_ref())?;
            let mut reported = None;
            if let Some(follows_up) = task.follows_up {
                let found = self.find_entry(follows_up).await?;
                task::check_follow_up(follows_up, found.as_ref(), &task.creator, task.staleness)
                    .map_err(|refusal| refusal.at(position))?;
                reported = repair::reported(task.kind.kind, found.as_ref());
            }
            reports.push(reported);
            let not_duplicates = task.guard.as_deref().unwrap_or_default();
            guard::check_named(not_duplicates, self.next_number)
                .map_err(|refusal| refusal.at(position))?;
        }
        let named: Vec<u64> = tasks
            .iter()
            .flat_map(|planned| planned.task.depends_on.iter().copied())
            .collect();
        let statuses = self.statuses(&named).await?;
        let planned: Vec<(&[u64], &[u64])> = tasks
            .iter()
            .map(|planned| {
                (
                    planned.task.depends_on.as_slice(),
                    planned.depends_on_new.as_slice(),
                )
            })
            .collect();
        let dependencies = dependency::plan_call(self.next_number, &planned, |other| {
            statuses.get(&other).copied()
        })?;
        let costs = self.check_call_horizon(tasks, &dependencies).await?;
        let open = self.guarded_against().await?;
        let open: Vec<guard::OpenTask<'_>> = open.iter().map(OpenRow::guarded).collect();
        guard::check_reported(&reports)?;
        let new: Vec<guard::Guarded<'_>> = tasks
            .iter()
            .zip(reports)
            .map(|(planned, reports)| planned.task.guarded(reports))
            .collect();
        let Err(blocked) = guard::bulk(&new, &open) else {
            return Ok((dependencies, costs));
        };
        let numbers: Vec<u64> = blocked
            .iter()
            .flat_map(|blocked| {
                blocked
                    .blocking
                    .iter()
                    .chain(&blocked.named)
                    .chain(&blocked.equal)
            })
            .copied()
            .collect();
        let entries =
            record::entries_in_order(&mut self.transaction, self.project, &numbers).await?;
        let titles: Vec<&str> = new.iter().map(|task| task.title).collect();

        Err(guard::call_refusal(blocked, &titles, |number| {
            entries
                .iter()
                .find(|entry| entry.task.number == number)
                .map(|entry| entry.to_summary(staleness))
        })
        .into())
    }

    /// Refuses a `create_tasks` call whose `tasks`, with `dependencies`,
    /// would take one that is no checkpoint past the planning horizon, and
    /// returns what the dependencies cost.
    async fn check_call_horizon(
        &mut self,
        tasks: &[PlannedTask],
        dependencies: &[Vec<u64>],
    ) -> Result<Vec<Cost>, SyncError> {
        if dependencies.iter().all(Vec::is_empty) {
            return Ok(Vec::new());
        }
        let (before, _) = self.open_graph().await?;
        let first = self.next_number;
        let after = checkpoint::with_created(
            &before,
            dependencies
                .iter()
                .zip(first..)
                .map(|(depends_on, number)| (number, depends_on.as_slice())),
        );
        let position = |number: u64| {
            number
                .checked_sub(first)
                .and_then(|offset| usize::try_from(offset).ok())
                .filter(|offset| *offset < tasks.len())
        };

        // A call deepens none of the tasks it does not create.
        checkpoint::check_horizon(
            &before,
            &after,
            |number| {
                position(number)
                    .is_some_and(|offset| tasks[offset].task.kind.kind == TaskKind::Checkpoint)
            },
            "depends_on",
            |number| position(number).map(|offset| offset + 1),
        )?;

        Ok(dependency::costs(&before, &after))
    }

    /// Stores `task` as the project's next task, appending `task_created`,
    /// answers its forecast from the project's standing decision when one
    /// matches, and returns its number.
    pub(crate) async fn insert_task(&mut self, task: &NewTask) -> Result<u64, SyncError> {
        let number = self.next_number;
        let now_ms = task.staleness.now_ms.cast_signed();
        let spike = task.kind.spike.as_ref();
        let review = task.kind.review.as_ref();
        let asked = task.draft.human_input.as_ref();
        sqlx::query(
            "INSERT INTO tasks (project_id, number, milestone_id, title, brief, status, \
             created_by, created_by_github_id, created_at_ms, updated_at_ms, follows_up, kind, \
             found_in_target, found_in_label, repository, acceptance_criteria, human_input_level, \
             human_input_kind, human_input_when, human_input_what, human_input_topic, \
             human_input_set_at_ms, spike_hypothesis, spike_signal, spike_time_box_hours, \
             spike_out_of_scope, review_lens, review_since_seq, review_since_ms, \
             review_time_box_hours) VALUES ($1, $2, (SELECT id FROM milestones WHERE project_id = \
             $1 AND number = $3), $4, $5, $6, $7, $20, $8, $8, $9, $10, $11, $12, $13, $14, $15, \
             $16, $17, $18, $19, CASE WHEN $15::text IS NULL THEN NULL ELSE $8 END, $21, $22, \
             $23, $24, $25, $26, $27, $28)",
        )
        .bind(self.project)
        .bind(number.cast_signed())
        .bind(bound(task.draft.milestone))
        .bind(&task.draft.title)
        .bind(&task.draft.brief)
        .bind(record::status_text(TaskStatus::Open))
        .bind(&task.creator.github_login)
        .bind(now_ms)
        .bind(task.follows_up.map(bound))
        .bind(task.kind.kind.as_str())
        .bind(
            task.kind
                .found_in
                .as_ref()
                .map(|found| found.target.as_str()),
        )
        .bind(
            task.kind
                .found_in
                .as_ref()
                .and_then(|found| found.label.as_deref()),
        )
        .bind(task.repository.as_deref())
        .bind(&task.draft.acceptance_criteria)
        .bind(asked.map(|forecast| forecast.level.as_str()))
        .bind(asked.and_then(|forecast| forecast.kind).map(Kind::as_str))
        .bind(asked.and_then(|forecast| forecast.when).map(When::as_str))
        .bind(asked.and_then(|forecast| forecast.what.as_deref()))
        .bind(asked.and_then(|forecast| forecast.topic).map(Topic::as_str))
        .bind(bound(task.creator.github_id))
        .bind(spike.map(|spike| spike.hypothesis.as_str()))
        .bind(spike.map(|spike| spike.signal.as_str()))
        .bind(spike.map(|spike| bound(spike.time_box_hours)))
        .bind(spike.map(|spike| spike.out_of_scope.as_slice()))
        .bind(review.map(|review| review.lens.as_str()))
        .bind(review.map(|review| bound(review.since_seq)))
        .bind(review.map(|review| bound(review.since_ms)))
        .bind(review.map(|review| bound(review.time_box_hours)))
        .execute(&mut *self.transaction)
        .await?;
        self.next_number += 1;
        let seq = self
            .append(
                Subject::task_in(number, task.draft.milestone),
                EventKind::TaskCreated,
                &task.creator,
                task.event_session(),
                task.event_body(),
                task.staleness.now_ms,
            )
            .await?;
        for (place, link) in task.links.iter().enumerate() {
            self.insert_link(number, link, seq, place).await?;
        }
        let forecast = task
            .draft
            .human_input
            .clone()
            .map(|forecast| forecast.at(task.staleness.now_ms));
        self.answer_from_decision(number, (forecast.as_ref(), None), task.staleness.now_ms)
            .await?;

        Ok(number)
    }

    /// Gives task `number` the claim `request` asks for as `decision`
    /// allows, ending a live claim, and records it.
    pub(crate) async fn grant(
        &mut self,
        number: u64,
        request: &ClaimRequest,
        decision: ClaimDecision,
    ) -> Result<(), SyncError> {
        let hold = request.hold();
        self.end_claim(number, hold.claimed_at_ms).await?;
        sqlx::query(
            "INSERT INTO claims (project_id, task_number, id_hash, github_id, github_login, \
             session, claimed_at_ms, last_activity_at_ms, worker) VALUES ($1, $2, $3, $4, $5, $6, \
             $7, $8, $9)",
        )
        .bind(self.project)
        .bind(number.cast_signed())
        .bind(request.id_hash.as_bytes())
        .bind(hold.account.github_id.cast_signed())
        .bind(&hold.account.github_login)
        .bind(&hold.session)
        .bind(hold.claimed_at_ms.cast_signed())
        .bind(hold.last_activity_at_ms.cast_signed())
        .bind(&hold.worker)
        .execute(&mut *self.transaction)
        .await?;
        self.append(
            Subject::task(number),
            decision.event_kind(),
            &request.account,
            request.session.clone(),
            None,
            hold.claimed_at_ms,
        )
        .await?;

        Ok(())
    }

    /// Returns `request` as [`claim::check_worker`] accepts it against the
    /// names of its account's workers, read in this transaction. A request
    /// that names no worker reads none.
    pub(crate) async fn checked_worker(
        &mut self,
        request: ClaimRequest,
    ) -> Result<ClaimRequest, SyncError> {
        if request.worker.is_none() {
            return Ok(request);
        }
        let workers: Vec<String> =
            sqlx::query_scalar("SELECT name FROM workers WHERE github_id = $1")
                .bind(request.account.github_id.cast_signed())
                .fetch_all(&mut *self.transaction)
                .await?;

        Ok(claim::check_worker(request, &workers)?)
    }

    /// Returns the session label of task `number`'s live claim when `proof`
    /// is the hash of its `claim_id`, by [`claim::check_proof`].
    pub(crate) async fn proven_session(
        &mut self,
        number: u64,
        proof: &SecretHash,
    ) -> Result<Option<String>, SyncError> {
        let entry = self.entry(number).await?;
        let live: Option<[u8; 32]> = sqlx::query_scalar(
            "SELECT id_hash FROM claims WHERE project_id = $1 AND task_number = $2 AND \
             ended_at_ms IS NULL",
        )
        .bind(self.project)
        .bind(bound(number))
        .fetch_optional(&mut *self.transaction)
        .await?;
        let live = live.map(SecretHash::from_bytes);
        let events = if live.as_ref() == Some(proof) {
            Vec::new()
        } else {
            self.claim_events(number).await?
        };
        claim::check_proof(&entry.task, live.as_ref(), proof, &events)?;

        Ok(entry.hold.and_then(|hold| hold.session))
    }

    /// Counts `at_ms` as the activity of task `number`'s live claim.
    pub(crate) async fn touch_claim(&mut self, number: u64, at_ms: u64) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE claims SET last_activity_at_ms = $3 WHERE project_id = $1 AND task_number = \
             $2 AND ended_at_ms IS NULL",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Changes until when task `number`'s live claim is marked held, as `held`
    /// says.
    pub(crate) async fn mark_held(
        &mut self,
        number: u64,
        held: HeldChange,
    ) -> Result<(), SyncError> {
        let until_ms = match held {
            HeldChange::Keep => return Ok(()),
            HeldChange::Clear => None,
            HeldChange::Until(until_ms) => Some(until_ms),
        };
        sqlx::query(
            "UPDATE claims SET held_until_ms = $3 WHERE project_id = $1 AND task_number = $2 AND \
             ended_at_ms IS NULL",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(until_ms.map(u64::cast_signed))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Appends `time_box_passed` for task `number` as `actor` at `at_ms`
    /// when [`time_box::due`] says its write found the box passed, and
    /// returns what it found.
    pub(crate) async fn note_time_box(
        &mut self,
        number: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Option<Passed>, SyncError> {
        let entry = self.entry(number).await?;
        let last: Option<i64> = sqlx::query_scalar(
            "SELECT max(at_ms) FROM events WHERE project_id = $1 AND task_number = $2 AND kind = \
             'time_box_passed'",
        )
        .bind(self.project)
        .bind(bound(number))
        .fetch_one(&mut *self.transaction)
        .await?;
        let last = last.map(i64::cast_unsigned);
        let Some(passed) = time_box::due(&entry, actor.github_id, last, at_ms) else {
            return Ok(None);
        };
        let session = entry.hold.and_then(|hold| hold.session);
        self.append(
            Subject::task(number),
            EventKind::TimeBoxPassed,
            actor,
            session,
            None,
            at_ms,
        )
        .await?;

        Ok(Some(passed))
    }

    /// Ends task `number`'s live claim at `at_ms`, if it has one, and drops
    /// the time it was marked held until.
    pub(crate) async fn end_claim(&mut self, number: u64, at_ms: u64) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE claims SET ended_at_ms = $3, held_until_ms = NULL WHERE project_id = $1 AND \
             task_number = $2 AND ended_at_ms IS NULL",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Closes task `number` as `status` at `at_ms`, with the outcome of
    /// finished work or the reason of a cancellation, which drops its vector,
    /// ends its live claim, and clears its block in the same statement, as
    /// `tasks_blocked_open` and `tasks_blocked_wait_blocked` require.
    pub(crate) async fn close(
        &mut self,
        number: u64,
        status: TaskStatus,
        finish: Finish,
        confirmed: bool,
        at_ms: u64,
    ) -> Result<(), SyncError> {
        self.end_claim(number, at_ms).await?;
        sqlx::query(
            "UPDATE tasks SET status = $3, closed_at_ms = $4, summary = $5, result_url = $6, \
             criteria_confirmed = $7, spike_outcome = $8, blocked_reason = NULL, blocked_at_ms = \
             NULL, blocked_waits_on = NULL, blocked_waits_on_github_id = NULL, \
             blocked_waits_on_github_login = NULL, blocked_check_at_ms = NULL, embedding = NULL, \
             embedding_model = NULL WHERE project_id = $1 AND number = $2",
        )
        .bind(self.project)
        .bind(bound(number))
        .bind(record::status_text(status))
        .bind(at_ms.cast_signed())
        .bind(finish.summary)
        .bind(finish.result_url)
        .bind(confirmed)
        .bind(finish.outcome.map(SpikeOutcome::as_str))
        .execute(&mut *self.transaction)
        .await?;

        Ok(())
    }

    /// Appends the event `kind` naming `subject` as `actor`, marks the task
    /// and the milestone it names changed at `at_ms`, and returns the
    /// event's `seq`.
    pub(crate) async fn append(
        &mut self,
        subject: Subject,
        kind: EventKind,
        actor: &Account,
        session: Option<String>,
        body: Option<String>,
        at_ms: u64,
    ) -> Result<u64, SyncError> {
        self.append_by(subject, kind, (&actor.github_login, session), body, at_ms)
            .await
    }

    /// Appends the event `kind` naming `subject` as the account whose login
    /// is the first of `actor`, with the session label that is its second,
    /// marks the task and the milestone it names changed at `at_ms`, and
    /// returns the event's `seq`.
    pub(crate) async fn append_by(
        &mut self,
        subject: Subject,
        kind: EventKind,
        (actor, session): (&str, Option<String>),
        body: Option<String>,
        at_ms: u64,
    ) -> Result<u64, SyncError> {
        let seq = self.next_seq;
        let task = subject.task.map(bound);
        let milestone = subject.milestone.map(bound);
        sqlx::query(
            "INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, \
             session, body, at_ms) VALUES ($1, $2, $3, (SELECT id FROM milestones WHERE \
             project_id = $1 AND number = $4), $5, $6, $7, $8, $9)",
        )
        .bind(self.project)
        .bind(seq.cast_signed())
        .bind(task)
        .bind(milestone)
        .bind(kind.as_str())
        .bind(actor)
        .bind(session)
        .bind(body)
        .bind(at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;
        sqlx::query("UPDATE tasks SET updated_at_ms = $3 WHERE project_id = $1 AND number = $2")
            .bind(self.project)
            .bind(task)
            .bind(at_ms.cast_signed())
            .execute(&mut *self.transaction)
            .await?;
        sqlx::query(
            "UPDATE milestones SET updated_at_ms = $3 WHERE project_id = $1 AND number = $2",
        )
        .bind(self.project)
        .bind(milestone)
        .bind(at_ms.cast_signed())
        .execute(&mut *self.transaction)
        .await?;
        self.next_seq += 1;

        Ok(seq)
    }

    /// Stores the project's counters and commits the change.
    pub(crate) async fn commit(mut self) -> Result<(), SyncError> {
        sqlx::query(
            "UPDATE projects SET next_task_number = $2, next_milestone_number = $3, \
             next_event_seq = $4 WHERE id = $1",
        )
        .bind(self.project)
        .bind(self.next_number.cast_signed())
        .bind(self.next_milestone.cast_signed())
        .bind(self.next_seq.cast_signed())
        .execute(&mut *self.transaction)
        .await?;

        Ok(self.transaction.commit().await?)
    }
}

/// An open task's row as the duplicate guard compares it.
struct OpenRow {
    follows_up: Option<u64>,
    kind: TaskKind,
    milestone: u64,
    number: u64,
    title: String,
}

impl OpenRow {
    /// Returns the task as [`guard::OpenTask`].
    fn guarded(&self) -> guard::OpenTask<'_> {
        guard::OpenTask {
            number: self.number,
            title: self.title.as_str(),
            milestone: self.milestone,
            follows_up: self.follows_up,
            kind: self.kind,
        }
    }
}
