//! Sessions whose chat turns orchestrate their execution graphs, the
//! directives their orchestrator turns sent, and their provider-call pool.

use std::sync::Arc;

use ag_session::{ExtendGraphBudgetRequest, SessionMessageKind, stored_message_content};
use async_trait::async_trait;
use sqlx::{SqliteConnection, SqlitePool};

use crate::connection::{begin_read, begin_write};
use crate::execution_graph::SqliteGraphRepository;
use crate::session_message::SessionMessageStore;
use crate::{DbError, TimestampSource};

/// Why a directive was refused because its session's orchestrator is off:
/// it was pending or waiting for a confirmation when the user switched the
/// orchestrator off, or its turn persisted after that.
pub const ORCHESTRATOR_OFF_REFUSAL: &str = "the orchestrator was switched off";

/// The orchestration state of one session, which the approval of its
/// first graph proposal creates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionOrchestration {
    /// Automatic turns counted in the current row, since the user last
    /// wrote: the queued one and those that applied a directive.
    pub automatic_turn_count: u64,
    /// When the session first orchestrated its graphs, in Unix seconds: no
    /// settlement of work dispatched before it is recorded. Switching the
    /// orchestrator off and on leaves it as it is.
    pub enabled_at: i64,
    /// Whether the session was told that its automatic turns stopped, at
    /// their cap or for its pool, since the user last wrote.
    pub is_automatic_turn_stop_announced: bool,
    /// Whether the host may start automatic turns in the session.
    pub is_automatic_turn_enabled: bool,
    /// Whether the session's chat turns orchestrate its graphs.
    pub is_enabled: bool,
    /// Provider calls the orchestrator has allotted from the pool.
    pub provider_call_allotted_count: u64,
    /// Provider calls the orchestrator may allot in all.
    pub provider_call_pool_limit: u64,
    /// When the orchestrator was last switched on, in Unix seconds, and
    /// `enabled_at` until it is switched off and on again: no settlement of
    /// an execution that finished before it is recorded.
    pub switched_on_at: i64,
}

impl SessionOrchestration {
    /// Provider calls one automatic turn allots from the pool.
    pub const AUTOMATIC_TURN_CALLS: u64 = 3;
    /// Automatic turns that applied a directive a session runs in a row
    /// before the user writes again.
    pub const AUTOMATIC_TURN_CAP: u64 = 3;
    /// Settlement events one automatic turn holds at most: as many as a
    /// brief lists, so it shows every one it holds.
    pub const AUTOMATIC_TURN_EVENTS: u32 = 16;
    /// Longest, in seconds, a session's newest unclaimed event can start an
    /// automatic turn. Older events wait for the user's next brief, so a
    /// session left alone, such as one the first start after an upgrade
    /// finds, starts no turn nobody asked for.
    pub const AUTOMATIC_TURN_EVENT_MAX_AGE_SECONDS: i64 = 60 * 60;
    /// Provider calls a session's pool starts with.
    pub const DEFAULT_PROVIDER_CALL_POOL: u64 = 200;
}

/// What claiming an automatic turn of a session found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AutomaticTurnClaim {
    /// The turn is queued as the `ordinal`th counted automatic turn in a
    /// row and holds `events`, oldest first, which it shows. Once it
    /// persists, the events its record lists count as shown and the others
    /// are unclaimed again.
    Claimed {
        /// The events the turn holds.
        events: Vec<OrchestrationEventRecord>,
        /// The turn's place in the row, from 1.
        ordinal: u64,
    },
    /// Nothing to act on: the session does not orchestrate, its automatic
    /// turns are off, one is queued already, or no event is unclaimed.
    Nothing,
    /// The session ran its automatic turns in a row since the user last
    /// wrote; `announce` is set only the first time this is found.
    CapReached {
        /// Whether to tell the user now.
        announce: bool,
    },
    /// The pool has fewer calls left than an automatic turn allots;
    /// `announce` is set only the first time this is found.
    PoolExhausted {
        /// Whether to tell the user now.
        announce: bool,
        /// Calls the pool has left.
        left: u64,
    },
}

/// Why an automatic turn that never persisted is released.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutomaticTurnRelease {
    /// It failed: it stays counted, so a provider that fails every
    /// automatic turn stops them at the cap until the user writes.
    Failed,
    /// It was stopped, skipped, found nothing it could act on, or a
    /// restart ended it: it no longer counts.
    Abandoned,
}

/// Where one recorded orchestrator directive stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrchestratorDirectiveState {
    /// Recorded with its turn and not applied yet.
    Pending,
    /// The host applied it.
    Applied,
    /// The host refused it, when it was recorded or applied.
    Refused,
    /// A cancel that waits for the user to confirm it.
    AwaitingConfirmation,
    /// A cancel the user confirmed, which the host then applied.
    Confirmed,
    /// A cancel the user declined.
    Declined,
}

impl OrchestratorDirectiveState {
    /// The state as the table stores it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Applied => "applied",
            Self::Refused => "refused",
            Self::AwaitingConfirmation => "awaiting_confirmation",
            Self::Confirmed => "confirmed",
            Self::Declined => "declined",
        }
    }

    /// Reads a stored state.
    fn parse(state: &str) -> Result<Self, DbError> {
        Ok(match state {
            "pending" => Self::Pending,
            "applied" => Self::Applied,
            "refused" => Self::Refused,
            "awaiting_confirmation" => Self::AwaitingConfirmation,
            "confirmed" => Self::Confirmed,
            "declined" => Self::Declined,
            _ => {
                return Err(DbError::InvalidData {
                    entity: "orchestrator directive",
                    reason: "unknown state".to_string(),
                });
            }
        })
    }
}

/// The identity of one directive: its turn's batch and its position in it.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct OrchestratorDirectiveKey {
    /// The batch of the turn that sent it.
    pub batch_id: String,
    /// Its zero-based position among the batch's directives.
    pub position: u32,
}

/// One directive a turn's persistence records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NewOrchestratorDirective {
    /// The host's account of a refusal; empty for a pending directive.
    pub detail: String,
    /// The validated directive with its resolved targets, as JSON the host
    /// defines.
    pub directive: String,
    /// Its position in the batch.
    pub position: u32,
    /// [`OrchestratorDirectiveState::Pending`] or
    /// [`OrchestratorDirectiveState::Refused`].
    pub state: OrchestratorDirectiveState,
}

/// What an orchestrator turn's persistence records: its batch of
/// directives, the directives whose latest state its brief showed, and the
/// settlement events its brief showed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OrchestratorTurnRecord {
    /// The batch identity of the turn's directives.
    pub batch_id: String,
    /// The turn's directives, as the host read and checked them.
    pub directives: Vec<NewOrchestratorDirective>,
    /// Identities of the events the turn's brief showed, which the turn
    /// claims so no later brief shows them again. An automatic turn holds
    /// its events from when it is queued; the ones it does not list here
    /// are unclaimed again when it persists.
    pub events: Vec<i64>,
    /// Directives whose state the turn's brief reported, with that state.
    pub reported: Vec<ReportedOrchestratorDirective>,
}

/// What settled in an orchestrated session's graphs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrchestrationEventKind {
    /// Every node of a graph settled and the graph completed.
    GraphSettled,
    /// A node asked a question and waits for an answer.
    NodeAsked,
    /// A node failed.
    NodeFailed,
    /// A node succeeded.
    NodeSucceeded,
}

impl OrchestrationEventKind {
    /// The stored name of the kind.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GraphSettled => "graph_settled",
            Self::NodeAsked => "node_asked",
            Self::NodeFailed => "node_failed",
            Self::NodeSucceeded => "node_succeeded",
        }
    }

    /// Reads a stored kind.
    ///
    /// # Errors
    /// Fails for a name no kind has.
    pub fn parse(kind: &str) -> Result<Self, DbError> {
        match kind {
            "graph_settled" => Ok(Self::GraphSettled),
            "node_asked" => Ok(Self::NodeAsked),
            "node_failed" => Ok(Self::NodeFailed),
            "node_succeeded" => Ok(Self::NodeSucceeded),
            _ => Err(DbError::InvalidData {
                entity: "session orchestration event",
                reason: "an unknown event kind".to_string(),
            }),
        }
    }
}

/// One settlement the driver records for an orchestrated session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NewOrchestrationEvent {
    /// The bounded, cleaned text the next brief shows.
    pub excerpt: String,
    /// The settled execution's identity, or the completed graph's revision;
    /// with the kind, graph, and node, it records the event once.
    pub execution: String,
    /// The graph.
    pub graph_id: String,
    /// What settled.
    pub kind: OrchestrationEventKind,
    /// The node; empty for a completed graph.
    pub node_id: String,
    /// The chat's account of it; `None` when another notice already gives
    /// one, such as a node's question or an output awaiting approval.
    pub notice: Option<String>,
}

/// One recorded settlement as a brief shows it: one no turn claimed yet, or
/// one an automatic turn holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrchestrationEventRecord {
    /// The text the brief shows.
    pub excerpt: String,
    /// The graph.
    pub graph_id: String,
    /// The event's identity, which a turn claims.
    pub id: i64,
    /// What settled.
    pub kind: OrchestrationEventKind,
    /// The node; empty for a completed graph.
    pub node_id: String,
}

/// What publishing an orchestrator directive's graph proposal takes from
/// the session's pool, and records for the directive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PoolAllotment {
    /// Calls allotted from the pool to a new graph's budget; zero for an
    /// expansion, which spends from its graph's budget.
    pub calls: u64,
    /// What the directive records once applied.
    pub detail: String,
    /// The directive, still pending.
    pub directive: OrchestratorDirectiveKey,
}

/// One directive a brief reported, with the state it reported. It counts as
/// reported only while it still holds that state, so a change during the
/// turn reaches the next brief.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportedOrchestratorDirective {
    /// The directive.
    pub key: OrchestratorDirectiveKey,
    /// The state the brief reported.
    pub state: OrchestratorDirectiveState,
}

/// One recorded directive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrchestratorDirectiveRecord {
    /// When its turn recorded it, in Unix seconds.
    pub created_at: i64,
    /// The host's account of where it stands.
    pub detail: String,
    /// The validated directive, as recorded.
    pub directive: String,
    /// Its identity.
    pub key: OrchestratorDirectiveKey,
    /// Where it stands.
    pub state: OrchestratorDirectiveState,
}

/// The outcome of allotting a budget extension from a session's pool.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PoolGrant {
    /// The calls were allotted and the budget extended; `left` calls remain
    /// in the pool.
    Granted {
        /// Calls the pool has left.
        left: u64,
    },
    /// The pool has only `left` calls, fewer than asked; nothing changed.
    Short {
        /// Calls the pool has left.
        left: u64,
    },
    /// The directive is no longer pending, so nothing changed.
    Settled,
}

/// Persistence boundary for session orchestration.
///
/// The orchestration row is created only inside the approval of a
/// session's graph proposal; directives are recorded only inside the
/// persistence of the turn that sent them. Deleting a session deletes both.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
#[async_trait]
pub trait SessionOrchestrationRepository: Send + Sync {
    /// Reads the orchestration state of `session_id`, or `None` when the
    /// session never approved a graph proposal.
    async fn load_session_orchestration(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionOrchestration>, DbError>;

    /// Lists the directives of `session_id` in `state`, oldest batch first
    /// and in batch order.
    async fn orchestrator_directives(
        &self,
        session_id: &str,
        state: OrchestratorDirectiveState,
    ) -> Result<Vec<OrchestratorDirectiveRecord>, DbError>;

    /// Lists the directives of `session_id` whose latest state no brief
    /// reported yet, leaving out pending ones, oldest first.
    async fn unreported_orchestrator_directives(
        &self,
        session_id: &str,
    ) -> Result<Vec<OrchestratorDirectiveRecord>, DbError>;

    /// Moves the directive `key` from `from` to `to` with `detail`, so a
    /// later brief reports it again. Returns `false`, changing nothing,
    /// when it is not in `from`, which makes every transition happen once.
    async fn settle_orchestrator_directive(
        &self,
        key: &OrchestratorDirectiveKey,
        from: OrchestratorDirectiveState,
        to: OrchestratorDirectiveState,
        detail: &str,
    ) -> Result<bool, DbError>;

    /// Allots `request`'s calls from the pool of `session_id` and records
    /// the budget extension, then marks the pending directive `key` applied
    /// with `detail`, in one transaction.
    ///
    /// # Errors
    /// Fails, changing nothing, when the session does not orchestrate or
    /// the extension cannot be recorded, such as for a stale revision.
    async fn extend_graph_budget_from_pool(
        &self,
        key: &OrchestratorDirectiveKey,
        session_id: &str,
        request: &ExtendGraphBudgetRequest,
        detail: &str,
    ) -> Result<PoolGrant, DbError>;

    /// Raises the pool of `session_id` by `additional_calls` under the
    /// identity `action_id`. Returns `false` for an identical redelivery,
    /// which adds nothing.
    ///
    /// # Errors
    /// Fails when the session does not orchestrate, the count is not
    /// positive, or the identity names a different extension.
    async fn extend_session_call_pool(
        &self,
        session_id: &str,
        action_id: &str,
        additional_calls: u64,
    ) -> Result<bool, DbError>;

    /// Whether each of `events` of `session_id` would be new to
    /// [`Self::record_orchestration_events`], by their identity alone, in
    /// one read, so a caller builds only what new ones carry.
    async fn recordable_orchestration_events(
        &self,
        session_id: &str,
        events: &[NewOrchestrationEvent],
    ) -> Result<Vec<bool>, DbError>;

    /// Records `events` of `session_id` once each, in one transaction, and
    /// returns how many are new. A session that does not orchestrate its
    /// graphs, or whose orchestrator is off, records none. A node event
    /// needs the node's latest execution, and a graph event some execution
    /// of the graph, to be created at or after `enabled_at`, when the
    /// session first orchestrated, and to have finished at or after
    /// `switched_on_at`, or not yet, so what settled while the orchestrator
    /// was off is never recorded. A repeated event, as from a restarted or
    /// repeated reconcile, is not new and changes nothing.
    async fn record_orchestration_events(
        &self,
        session_id: &str,
        events: &[NewOrchestrationEvent],
    ) -> Result<u64, DbError>;

    /// Lists, oldest first, the notices of `session_id`'s events not
    /// announced yet, each with its event's identity.
    async fn unannounced_orchestration_events(
        &self,
        session_id: &str,
    ) -> Result<Vec<(i64, String)>, DbError>;

    /// Marks the event `event_id` of `session_id` announced and appends
    /// `message`, its notice, to the session's transcript, in one
    /// transaction. Returns whether this call announced it: an event already
    /// announced, as by another process, appends nothing, and a failed
    /// append leaves it unannounced.
    async fn announce_orchestration_event(
        &self,
        session_id: &str,
        event_id: i64,
        message: &str,
    ) -> Result<bool, DbError>;

    /// Lists, oldest first, at most `limit` events of `session_id` that a
    /// user turn's brief shows, with how many such events exist in all:
    /// the ones no turn claimed, and the ones an automatic turn held and
    /// was released with. A row of a kind this version does not know is
    /// left out, with a warning, and stays where it is.
    async fn unclaimed_orchestration_events(
        &self,
        session_id: &str,
        limit: u32,
    ) -> Result<(Vec<OrchestrationEventRecord>, u64), DbError>;

    /// Refuses, with `detail`, every directive still pending or waiting
    /// for a confirmation, such as the ones a restart left behind, so none
    /// is applied or asked late. Returns how many it refused.
    async fn refuse_unsettled_orchestrator_directives(&self, detail: &str) -> Result<u64, DbError>;

    /// Switches the orchestrator of `session_id`, and its automatic turns
    /// with it, on or off, in one transaction. Switching off refuses, with
    /// [`ORCHESTRATOR_OFF_REFUSAL`], every directive of the session still
    /// pending or waiting for a confirmation. Switching on sets
    /// `switched_on_at` to now, so nothing that settled while it was off is
    /// ever recorded, while work still running then is recorded when it
    /// settles; `enabled_at` stays, and events recorded before it was
    /// switched off stay for the next brief. Returns
    /// how many directives it refused, or `None` when the session does not
    /// orchestrate or is already in that state.
    ///
    /// # Errors
    /// Fails when the store cannot be written.
    async fn set_session_orchestration_enabled(
        &self,
        session_id: &str,
        is_enabled: bool,
    ) -> Result<Option<u64>, DbError>;

    /// Whether `session_id` has something an automatic turn could act on,
    /// in one read: it orchestrates with automatic turns on, has none
    /// queued, and has an event no turn claimed, the newest of them younger
    /// than [`SessionOrchestration::AUTOMATIC_TURN_EVENT_MAX_AGE_SECONDS`].
    async fn awaits_automatic_turn(&self, session_id: &str) -> Result<bool, DbError>;

    /// Queues an automatic turn of `session_id` as `batch_id`, in one
    /// transaction: when the session orchestrates with automatic turns on,
    /// has none queued, has unclaimed events, has run fewer than
    /// [`SessionOrchestration::AUTOMATIC_TURN_CAP`] counted turns in a row,
    /// and has [`SessionOrchestration::AUTOMATIC_TURN_CALLS`] calls left in
    /// its pool, it counts the turn, allots its calls, clears the stop
    /// announcement, and claims the newest
    /// [`SessionOrchestration::AUTOMATIC_TURN_EVENTS`] unclaimed events for
    /// it, oldest first, so the event that started the turn is among them;
    /// older ones stay for the next turn or the user's next brief.
    ///
    /// The caller claims only while no user turn of the session is in
    /// flight: that turn's brief may already list an event the claim
    /// takes, which the user's turn then no longer claims, so the
    /// automatic turn would show it again.
    ///
    /// # Errors
    /// Fails when `batch_id` already names an automatic turn, or when the
    /// store cannot be read or written.
    async fn claim_automatic_turn(
        &self,
        session_id: &str,
        batch_id: &str,
    ) -> Result<AutomaticTurnClaim, DbError>;

    /// Lists, oldest first, the events the queued automatic turn
    /// `batch_id` of `session_id` holds; none once it finished or was
    /// released.
    async fn automatic_turn_events(
        &self,
        session_id: &str,
        batch_id: &str,
    ) -> Result<Vec<OrchestrationEventRecord>, DbError>;

    /// Ends the counting of the finished automatic turn `batch_id` of
    /// `session_id` once its directives were applied: when none of them
    /// was applied or confirmed, the turn no longer counts toward the
    /// automatic turns in a row. A turn that is not finished is left as it
    /// is. Returns whether it stopped counting.
    async fn settle_automatic_turn(
        &self,
        session_id: &str,
        batch_id: &str,
    ) -> Result<bool, DbError>;

    /// Releases the queued automatic turn `batch_id` of `session_id`, which
    /// ended before it persisted, as `release` says: its events show in the
    /// next user turn's brief instead of starting another automatic turn,
    /// and it stays counted only when it failed. Returns whether it was
    /// queued.
    async fn release_automatic_turn(
        &self,
        session_id: &str,
        batch_id: &str,
        release: AutomaticTurnRelease,
    ) -> Result<bool, DbError>;

    /// Releases every automatic turn still queued, such as the ones a
    /// restart ended, as abandoned, so none runs late. Returns how many it
    /// released.
    async fn release_unfinished_automatic_turns(&self) -> Result<u64, DbError>;

    /// Starts a new row of automatic turns for `session_id`, as a message
    /// the user wrote to its chat does: no earlier turn counts in it any
    /// more, so none can give a count back to the new row.
    async fn reset_automatic_turns(&self, session_id: &str) -> Result<(), DbError>;

    /// Claims, once per session, saying that `session_id`'s chat turns only
    /// read and delegate. Returns whether this call claimed it: `false`
    /// once it was said, as by another process, or when the session does
    /// not orchestrate its graphs.
    async fn claim_read_only_announcement(&self, session_id: &str) -> Result<bool, DbError>;
}

/// Records an orchestrator turn's directives and marks what its brief
/// reported, inside the caller's write transaction. A turn that persists
/// after its session's orchestrator was switched off records every
/// directive it sent pending as refused, with [`ORCHESTRATOR_OFF_REFUSAL`],
/// so none is applied.
pub(crate) async fn record_orchestrator_turn(
    connection: &mut SqliteConnection,
    session_id: &str,
    record: &OrchestratorTurnRecord,
    now: i64,
) -> Result<(), DbError> {
    let is_enabled = sqlx::query_scalar!(
        r#"
SELECT COUNT(*) AS "count!: i64"
FROM session_orchestration
WHERE session_id = ? AND is_enabled = 1
"#,
        session_id
    )
    .fetch_one(&mut *connection)
    .await?
        > 0;
    let mut has_pending = false;
    for directive in &record.directives {
        let position = i64::from(directive.position);
        let is_pending = directive.state == OrchestratorDirectiveState::Pending;
        let (state, detail) = if is_pending && !is_enabled {
            (
                OrchestratorDirectiveState::Refused,
                ORCHESTRATOR_OFF_REFUSAL,
            )
        } else {
            (directive.state, directive.detail.as_str())
        };
        has_pending |= state == OrchestratorDirectiveState::Pending;
        let settled_at = (state != OrchestratorDirectiveState::Pending).then_some(now);
        let state = state.as_str();
        sqlx::query!(
            r"
INSERT INTO session_orchestration_directive
    (batch_id, position, session_id, directive, state, detail, created_at, settled_at)
VALUES (?, ?, ?, ?, ?, ?, ?, ?)
",
            record.batch_id,
            position,
            session_id,
            directive.directive,
            state,
            detail,
            now,
            settled_at
        )
        .execute(&mut *connection)
        .await?;
    }
    claim_turn_events(connection, session_id, record, now).await?;
    // An automatic turn finishes as it persists; one that sends nothing to
    // apply applied nothing, so it no longer counts.
    let finished = sqlx::query!(
        r"
UPDATE session_orchestration_automatic_turn
SET state = 'finished', ended_at = ?
WHERE batch_id = ? AND session_id = ? AND state = 'queued'
",
        now,
        record.batch_id,
        session_id
    )
    .execute(&mut *connection)
    .await?
    .rows_affected();
    if finished == 1 && !has_pending {
        uncount_automatic_turn(connection, session_id, &record.batch_id).await?;
    }
    for reported in &record.reported {
        let position = i64::from(reported.key.position);
        let state = reported.state.as_str();
        sqlx::query!(
            r"
UPDATE session_orchestration_directive
SET is_reported = 1
WHERE batch_id = ? AND position = ? AND session_id = ? AND state = ?
",
            reported.key.batch_id,
            position,
            session_id,
            state
        )
        .execute(&mut *connection)
        .await?;
    }

    Ok(())
}

/// Refuses, with `detail`, every directive still pending or waiting for a
/// confirmation, of `session_id` or of every session when it is `None`,
/// and returns how many it refused.
async fn refuse_unsettled_directives(
    connection: &mut SqliteConnection,
    session_id: Option<&str>,
    detail: &str,
    now: i64,
) -> Result<u64, DbError> {
    let refused = sqlx::query!(
        r"
UPDATE session_orchestration_directive
SET state = 'refused', detail = ?1, is_reported = 0, settled_at = ?2
WHERE (?3 IS NULL OR session_id = ?3) AND state IN ('pending', 'awaiting_confirmation')
",
        detail,
        now,
        session_id
    )
    .execute(&mut *connection)
    .await?;

    Ok(refused.rows_affected())
}

/// Claims for the turn `record` the events its brief showed, inside the
/// caller's write transaction: an automatic turn first gives back all it
/// held, so what its record does not list goes to a later brief.
async fn claim_turn_events(
    connection: &mut SqliteConnection,
    session_id: &str,
    record: &OrchestratorTurnRecord,
    now: i64,
) -> Result<(), DbError> {
    // An automatic turn shows what it holds only as far as its record
    // lists it: everything it holds is unclaimed first, so what the record
    // does not list goes to a later brief.
    sqlx::query!(
        r"
UPDATE session_orchestration_event
SET claimed_batch_id = NULL, claimed_at = NULL
WHERE session_id = ? AND claimed_batch_id = ? AND EXISTS (
    SELECT 1
    FROM session_orchestration_automatic_turn
    WHERE batch_id = ? AND session_id = ? AND state = 'queued'
)
",
        session_id,
        record.batch_id,
        record.batch_id,
        session_id
    )
    .execute(&mut *connection)
    .await?;
    // A turn claims only events no other turn claimed, or that an
    // automatic turn released, so each reaches one brief.
    for event_id in &record.events {
        sqlx::query!(
            r"
UPDATE session_orchestration_event
SET claimed_batch_id = ?, claimed_at = ?
WHERE id = ? AND session_id = ? AND (
    claimed_batch_id IS NULL
    OR claimed_batch_id IN (
        SELECT batch_id
        FROM session_orchestration_automatic_turn
        WHERE session_id = ? AND state = 'released'
    )
)
",
            record.batch_id,
            now,
            event_id,
            session_id,
            session_id
        )
        .execute(&mut *connection)
        .await?;
    }

    Ok(())
}

/// Stops counting the automatic turn `batch_id` of `session_id` toward its
/// session's turns in a row, inside the caller's write transaction.
/// Returns whether it counted.
async fn uncount_automatic_turn(
    connection: &mut SqliteConnection,
    session_id: &str,
    batch_id: &str,
) -> Result<bool, DbError> {
    // The row's count drops only while the turn still counts, so a second
    // call takes nothing.
    let uncounted = sqlx::query!(
        r"
UPDATE session_orchestration
SET automatic_turn_count = MAX(automatic_turn_count - 1, 0)
WHERE session_id = ? AND EXISTS (
    SELECT 1
    FROM session_orchestration_automatic_turn
    WHERE batch_id = ? AND session_id = ? AND is_counted = 1
)
",
        session_id,
        batch_id,
        session_id
    )
    .execute(&mut *connection)
    .await?
    .rows_affected();
    sqlx::query!(
        "UPDATE session_orchestration_automatic_turn SET is_counted = 0 WHERE batch_id = ? AND \
         session_id = ?",
        batch_id,
        session_id
    )
    .execute(&mut *connection)
    .await?;

    Ok(uncounted == 1)
}

/// `SQLite` implementation of [`SessionOrchestrationRepository`].
#[derive(Clone)]
pub(crate) struct SqliteSessionOrchestrationRepository {
    pool: SqlitePool,
    timestamp_source: Arc<dyn TimestampSource>,
}

impl SqliteSessionOrchestrationRepository {
    /// Creates a session orchestration repository backed by `pool`.
    pub(crate) fn new(pool: SqlitePool, timestamp_source: Arc<dyn TimestampSource>) -> Self {
        Self {
            pool,
            timestamp_source,
        }
    }

    /// Reads one stored directive row.
    fn record(
        batch_id: String,
        position: i64,
        directive: String,
        state: &str,
        detail: String,
        created_at: i64,
    ) -> Result<OrchestratorDirectiveRecord, DbError> {
        Ok(OrchestratorDirectiveRecord {
            created_at,
            detail,
            directive,
            // The table keeps positions nonnegative and small.
            key: OrchestratorDirectiveKey {
                batch_id,
                position: u32::try_from(position).unwrap_or_default(),
            },
            state: OrchestratorDirectiveState::parse(state)?,
        })
    }

    /// Moves `key` from `from` to `to` inside the caller's transaction.
    pub(crate) async fn settle_in(
        connection: &mut SqliteConnection,
        key: &OrchestratorDirectiveKey,
        from: OrchestratorDirectiveState,
        to: OrchestratorDirectiveState,
        detail: &str,
        now: i64,
    ) -> Result<bool, DbError> {
        let position = i64::from(key.position);
        let (from, to) = (from.as_str(), to.as_str());
        let updated = sqlx::query!(
            r"
UPDATE session_orchestration_directive
SET state = ?, detail = ?, is_reported = 0, settled_at = ?
WHERE batch_id = ? AND position = ? AND state = ?
",
            to,
            detail,
            now,
            key.batch_id,
            position,
            from
        )
        .execute(&mut *connection)
        .await?;

        Ok(updated.rows_affected() == 1)
    }

    /// Whether the directive `key` of `session_id` is still pending, inside
    /// the caller's transaction.
    pub(crate) async fn is_pending_in(
        connection: &mut SqliteConnection,
        key: &OrchestratorDirectiveKey,
        session_id: &str,
    ) -> Result<bool, DbError> {
        let position = i64::from(key.position);
        let pending = OrchestratorDirectiveState::Pending.as_str();

        Ok(sqlx::query_scalar!(
            r#"
SELECT COUNT(*) AS "count!: i64"
FROM session_orchestration_directive
WHERE batch_id = ? AND position = ? AND session_id = ? AND state = ?
"#,
            key.batch_id,
            position,
            session_id,
            pending
        )
        .fetch_one(&mut *connection)
        .await?
            == 1)
    }

    /// Allots `calls` from the pool of `session_id`, inside the caller's
    /// transaction.
    pub(crate) async fn allot_in(
        connection: &mut SqliteConnection,
        session_id: &str,
        calls: u64,
    ) -> Result<(), DbError> {
        let calls = i64::try_from(calls).unwrap_or(i64::MAX);
        sqlx::query!(
            r"
UPDATE session_orchestration
SET provider_call_allotted_count = provider_call_allotted_count + ?
WHERE session_id = ?
",
            calls,
            session_id
        )
        .execute(&mut *connection)
        .await?;

        Ok(())
    }

    /// The pool of `session_id` as `(limit, allotted)`.
    pub(crate) async fn pool_in(
        connection: &mut SqliteConnection,
        session_id: &str,
    ) -> Result<(i64, i64), DbError> {
        let row = sqlx::query!(
            r#"
SELECT
    provider_call_pool_limit AS "limit!: i64",
    provider_call_allotted_count AS "allotted!: i64"
FROM session_orchestration
WHERE session_id = ?
"#,
            session_id
        )
        .fetch_optional(&mut *connection)
        .await?
        .ok_or_else(|| DbError::InvalidData {
            entity: "session orchestration",
            reason: "the session does not orchestrate its graphs".to_string(),
        })?;

        Ok((row.limit, row.allotted))
    }

    /// Why no automatic turn may start after `count` counted ones in a row
    /// with `left` calls in the pool, if one may not; `is_announced` is
    /// whether the user was already told.
    fn stopped_automatic_turn(
        count: u64,
        left: u64,
        is_announced: bool,
    ) -> Option<AutomaticTurnClaim> {
        if count >= SessionOrchestration::AUTOMATIC_TURN_CAP {
            Some(AutomaticTurnClaim::CapReached {
                announce: !is_announced,
            })
        } else if left < SessionOrchestration::AUTOMATIC_TURN_CALLS {
            Some(AutomaticTurnClaim::PoolExhausted {
                announce: !is_announced,
                left,
            })
        } else {
            None
        }
    }

    /// Queues the automatic turn `batch_id` of `session_id`, counts it,
    /// clears the stop announcement, allots its calls, and claims `events`
    /// for it, inside the caller's write transaction.
    async fn queue_automatic_turn_in(
        connection: &mut SqliteConnection,
        session_id: &str,
        batch_id: &str,
        events: &[OrchestrationEventRecord],
        now: i64,
    ) -> Result<(), DbError> {
        sqlx::query!(
            r"
INSERT INTO session_orchestration_automatic_turn (batch_id, session_id, state, created_at)
VALUES (?, ?, 'queued', ?)
",
            batch_id,
            session_id,
            now
        )
        .execute(&mut *connection)
        .await?;
        // A turn that may start again ends the stop that was announced, so
        // the next stop is announced too.
        sqlx::query!(
            r"
UPDATE session_orchestration
SET automatic_turn_count = automatic_turn_count + 1, is_automatic_turn_stop_announced = 0
WHERE session_id = ?
",
            session_id
        )
        .execute(&mut *connection)
        .await?;
        Self::allot_in(
            connection,
            session_id,
            SessionOrchestration::AUTOMATIC_TURN_CALLS,
        )
        .await?;
        for event in events {
            sqlx::query!(
                r"
UPDATE session_orchestration_event
SET claimed_batch_id = ?, claimed_at = ?
WHERE id = ? AND claimed_batch_id IS NULL
",
                batch_id,
                now,
                event.id
            )
            .execute(&mut *connection)
            .await?;
        }

        Ok(())
    }
}

#[async_trait]
impl SessionOrchestrationRepository for SqliteSessionOrchestrationRepository {
    async fn load_session_orchestration(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionOrchestration>, DbError> {
        let row = sqlx::query!(
            r#"
SELECT
    automatic_turn_count AS "automatic_turn_count!: i64",
    enabled_at AS "enabled_at!: i64",
    is_automatic_turn_stop_announced AS "is_automatic_turn_stop_announced!: bool",
    is_automatic_turn_enabled AS "is_automatic_turn_enabled!: bool",
    is_enabled AS "is_enabled!: bool",
    provider_call_allotted_count AS "provider_call_allotted_count!: i64",
    provider_call_pool_limit AS "provider_call_pool_limit!: i64",
    switched_on_at AS "switched_on_at!: i64"
FROM session_orchestration
WHERE session_id = ?
"#,
            session_id
        )
        .fetch_optional(&self.pool)
        .await?;
        // Table constraints keep every count nonnegative.
        let count = |value: i64| u64::try_from(value).unwrap_or_default();

        Ok(row.map(|row| SessionOrchestration {
            automatic_turn_count: count(row.automatic_turn_count),
            enabled_at: row.enabled_at,
            is_automatic_turn_stop_announced: row.is_automatic_turn_stop_announced,
            is_automatic_turn_enabled: row.is_automatic_turn_enabled,
            is_enabled: row.is_enabled,
            provider_call_allotted_count: count(row.provider_call_allotted_count),
            provider_call_pool_limit: count(row.provider_call_pool_limit),
            switched_on_at: row.switched_on_at,
        }))
    }

    async fn orchestrator_directives(
        &self,
        session_id: &str,
        state: OrchestratorDirectiveState,
    ) -> Result<Vec<OrchestratorDirectiveRecord>, DbError> {
        let state = state.as_str();
        let rows = sqlx::query!(
            r#"
SELECT
    batch_id AS "batch_id!: String",
    position AS "position!: i64",
    directive AS "directive!: String",
    state AS "state!: String",
    detail AS "detail!: String",
    created_at AS "created_at!: i64"
FROM session_orchestration_directive
WHERE session_id = ? AND state = ?
ORDER BY created_at, batch_id, position
"#,
            session_id,
            state
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                Self::record(
                    row.batch_id,
                    row.position,
                    row.directive,
                    &row.state,
                    row.detail,
                    row.created_at,
                )
            })
            .collect()
    }

    async fn unreported_orchestrator_directives(
        &self,
        session_id: &str,
    ) -> Result<Vec<OrchestratorDirectiveRecord>, DbError> {
        let rows = sqlx::query!(
            r#"
SELECT
    batch_id AS "batch_id!: String",
    position AS "position!: i64",
    directive AS "directive!: String",
    state AS "state!: String",
    detail AS "detail!: String",
    created_at AS "created_at!: i64"
FROM session_orchestration_directive
WHERE session_id = ? AND is_reported = 0 AND state <> 'pending'
ORDER BY created_at, batch_id, position
"#,
            session_id
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                Self::record(
                    row.batch_id,
                    row.position,
                    row.directive,
                    &row.state,
                    row.detail,
                    row.created_at,
                )
            })
            .collect()
    }

    async fn settle_orchestrator_directive(
        &self,
        key: &OrchestratorDirectiveKey,
        from: OrchestratorDirectiveState,
        to: OrchestratorDirectiveState,
        detail: &str,
    ) -> Result<bool, DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();
        let mut connection = self.pool.acquire().await?;

        Self::settle_in(&mut connection, key, from, to, detail, now).await
    }

    async fn extend_graph_budget_from_pool(
        &self,
        key: &OrchestratorDirectiveKey,
        session_id: &str,
        request: &ExtendGraphBudgetRequest,
        detail: &str,
    ) -> Result<PoolGrant, DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();
        let mut transaction = begin_write(&self.pool, "extend graph budget from pool").await?;
        let is_pending = Self::is_pending_in(&mut transaction, key, session_id).await?;
        if !is_pending {
            return Ok(PoolGrant::Settled);
        }
        let (limit, allotted) = Self::pool_in(&mut transaction, session_id).await?;
        let left = u64::try_from(limit - allotted).unwrap_or_default();
        // Bounded by the directive's call limit, so it fits.
        let calls = u64::try_from(request.additional_calls).unwrap_or(u64::MAX);
        if calls > left {
            return Ok(PoolGrant::Short { left });
        }
        SqliteGraphRepository::record_budget_extension_in(&mut transaction, request, now).await?;
        Self::allot_in(&mut transaction, session_id, calls).await?;
        Self::settle_in(
            &mut transaction,
            key,
            OrchestratorDirectiveState::Pending,
            OrchestratorDirectiveState::Applied,
            detail,
            now,
        )
        .await?;
        transaction.commit().await?;

        Ok(PoolGrant::Granted { left: left - calls })
    }

    async fn extend_session_call_pool(
        &self,
        session_id: &str,
        action_id: &str,
        additional_calls: u64,
    ) -> Result<bool, DbError> {
        let invalid = |reason: &str| DbError::InvalidData {
            entity: "session orchestration",
            reason: reason.to_string(),
        };
        let calls = i64::try_from(additional_calls)
            .ok()
            .filter(|calls| *calls > 0)
            .ok_or_else(|| invalid("add a positive number of provider calls"))?;
        let now = self.timestamp_source.now_timestamp_seconds();
        let mut transaction = begin_write(&self.pool, "extend session call pool").await?;
        let recorded = sqlx::query!(
            r#"
SELECT
    session_id AS "session_id!: String",
    additional_provider_call_count AS "calls!: i64"
FROM session_orchestration_pool_extension
WHERE id = ?
"#,
            action_id
        )
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(recorded) = recorded {
            if (recorded.session_id.as_str(), recorded.calls) != (session_id, calls) {
                return Err(invalid(
                    "pool extension identity was used for a different extension",
                ));
            }

            return Ok(false);
        }
        Self::pool_in(&mut transaction, session_id).await?;
        sqlx::query!(
            r"
INSERT INTO session_orchestration_pool_extension
    (id, session_id, additional_provider_call_count, created_at)
VALUES (?, ?, ?, ?)
",
            action_id,
            session_id,
            calls,
            now
        )
        .execute(&mut *transaction)
        .await?;
        sqlx::query!(
            r"
UPDATE session_orchestration
SET provider_call_pool_limit = provider_call_pool_limit + ?
WHERE session_id = ?
",
            calls,
            session_id
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(true)
    }

    async fn recordable_orchestration_events(
        &self,
        session_id: &str,
        events: &[NewOrchestrationEvent],
    ) -> Result<Vec<bool>, DbError> {
        let mut transaction = begin_read(&self.pool, "read orchestration events").await?;
        let mut recordable = Vec::with_capacity(events.len());
        for event in events {
            let kind = event.kind.as_str();
            // The same conditions the record checks, and no row yet.
            let is_new = sqlx::query_scalar!(
                r#"
SELECT EXISTS (
    SELECT 1
    FROM session_orchestration o
    WHERE o.session_id = ? AND o.is_enabled = 1 AND NOT EXISTS (
        SELECT 1
        FROM session_orchestration_event recorded
        WHERE recorded.session_id = o.session_id
            AND recorded.kind = ?
            AND recorded.graph_id = ?
            AND recorded.node_id = ?
            AND recorded.execution = ?
    ) AND EXISTS (
        SELECT 1
        FROM execution_graph_execution e
        WHERE e.execution_graph_id = ?
            AND (? = '' OR e.node_id = ?)
            AND e.created_at >= o.enabled_at
            AND COALESCE(
                (SELECT run.finished_at FROM agent_run run WHERE run.id = e.agent_run_id),
                (
                    SELECT operation.finished_at
                    FROM task_attempt attempt
                    JOIN session_operation operation
                        ON operation.id = attempt.session_operation_id
                    WHERE attempt.id = e.task_attempt_id
                ),
                o.switched_on_at
            ) >= o.switched_on_at
            AND (? = '' OR e.id = (
                SELECT MAX(latest.id)
                FROM execution_graph_execution latest
                WHERE latest.execution_graph_id = e.execution_graph_id
                    AND latest.node_id = e.node_id
            ))
    )
) AS "is_new!: bool"
"#,
                session_id,
                kind,
                event.graph_id,
                event.node_id,
                event.execution,
                event.graph_id,
                event.node_id,
                event.node_id,
                event.node_id
            )
            .fetch_one(&mut *transaction)
            .await?;
            recordable.push(is_new);
        }
        transaction.commit().await?;

        Ok(recordable)
    }

    async fn record_orchestration_events(
        &self,
        session_id: &str,
        events: &[NewOrchestrationEvent],
    ) -> Result<u64, DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();
        let mut transaction = begin_write(&self.pool, "record orchestration events").await?;
        let mut recorded = 0;
        for event in events {
            let kind = event.kind.as_str();
            let is_announced = event.notice.is_none();
            // Only a session whose orchestrator is on records, and only
            // settlements of executions created since it first orchestrated
            // that finished since it was last switched on.
            let inserted = sqlx::query!(
                r"
INSERT OR IGNORE INTO session_orchestration_event
    (session_id, kind, graph_id, node_id, execution, excerpt, notice, is_announced, created_at)
SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?
FROM session_orchestration o
WHERE o.session_id = ? AND o.is_enabled = 1 AND EXISTS (
    SELECT 1
    FROM execution_graph_execution e
    WHERE e.execution_graph_id = ?
        AND (? = '' OR e.node_id = ?)
        AND e.created_at >= o.enabled_at
        AND COALESCE(
            (SELECT run.finished_at FROM agent_run run WHERE run.id = e.agent_run_id),
            (
                SELECT operation.finished_at
                FROM task_attempt attempt
                JOIN session_operation operation ON operation.id = attempt.session_operation_id
                WHERE attempt.id = e.task_attempt_id
            ),
            o.switched_on_at
        ) >= o.switched_on_at
        AND (? = '' OR e.id = (
            SELECT MAX(latest.id)
            FROM execution_graph_execution latest
            WHERE latest.execution_graph_id = e.execution_graph_id
                AND latest.node_id = e.node_id
        ))
)
",
                session_id,
                kind,
                event.graph_id,
                event.node_id,
                event.execution,
                event.excerpt,
                event.notice,
                is_announced,
                now,
                session_id,
                event.graph_id,
                event.node_id,
                event.node_id,
                event.node_id
            )
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            recorded += inserted;
        }
        transaction.commit().await?;

        Ok(recorded)
    }

    async fn unannounced_orchestration_events(
        &self,
        session_id: &str,
    ) -> Result<Vec<(i64, String)>, DbError> {
        let rows = sqlx::query!(
            r#"
SELECT id AS "id!: i64", notice AS "notice!: String"
FROM session_orchestration_event
WHERE session_id = ? AND is_announced = 0 AND notice IS NOT NULL
ORDER BY id
"#,
            session_id
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().map(|row| (row.id, row.notice)).collect())
    }

    async fn announce_orchestration_event(
        &self,
        session_id: &str,
        event_id: i64,
        message: &str,
    ) -> Result<bool, DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();
        let mut transaction = begin_write(&self.pool, "announce orchestration event").await?;
        let marked = sqlx::query!(
            r"
UPDATE session_orchestration_event
SET is_announced = 1
WHERE id = ? AND session_id = ? AND is_announced = 0
",
            event_id,
            session_id
        )
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if marked == 0 {
            return Ok(false);
        }
        let content = stored_message_content(SessionMessageKind::WorkflowNotice, message);
        SessionMessageStore::append_normalized_in_transaction(
            &mut transaction,
            session_id,
            SessionMessageKind::WorkflowNotice,
            &content,
            now,
        )
        .await?;
        transaction.commit().await?;

        Ok(true)
    }

    async fn unclaimed_orchestration_events(
        &self,
        session_id: &str,
        limit: u32,
    ) -> Result<(Vec<OrchestrationEventRecord>, u64), DbError> {
        let mut transaction = begin_read(&self.pool, "load orchestration events").await?;
        // Events of an automatic turn that never finished show here too.
        let total = sqlx::query_scalar!(
            r#"
SELECT COUNT(*) AS "count!: i64"
FROM session_orchestration_event
WHERE session_id = ? AND (
    claimed_batch_id IS NULL
    OR claimed_batch_id IN (
        SELECT batch_id
        FROM session_orchestration_automatic_turn
        WHERE session_id = ? AND state = 'released'
    )
)
"#,
            session_id,
            session_id
        )
        .fetch_one(&mut *transaction)
        .await?;
        let limit = i64::from(limit);
        let rows = sqlx::query!(
            r#"
SELECT
    id AS "id!: i64",
    kind AS "kind!: String",
    graph_id AS "graph_id!: String",
    node_id AS "node_id!: String",
    excerpt AS "excerpt!: String"
FROM session_orchestration_event
WHERE session_id = ? AND (
    claimed_batch_id IS NULL
    OR claimed_batch_id IN (
        SELECT batch_id
        FROM session_orchestration_automatic_turn
        WHERE session_id = ? AND state = 'released'
    )
)
ORDER BY id
LIMIT ?
"#,
            session_id,
            session_id,
            limit
        )
        .fetch_all(&mut *transaction)
        .await?;
        transaction.commit().await?;
        let (events, skipped) = parsed_events(
            rows.into_iter()
                .map(|row| (row.id, row.kind, row.graph_id, row.node_id, row.excerpt)),
        );
        let total = u64::try_from(total).unwrap_or_default();

        Ok((events, total.saturating_sub(skipped)))
    }

    async fn refuse_unsettled_orchestrator_directives(&self, detail: &str) -> Result<u64, DbError> {
        // A read first, so a start with nothing left behind writes nothing
        // that other processes watching the database would notice.
        let pending = sqlx::query_scalar!(
            r#"
SELECT COUNT(*) AS "count!: i64"
FROM session_orchestration_directive
WHERE state IN ('pending', 'awaiting_confirmation')
"#
        )
        .fetch_one(&self.pool)
        .await?;
        if pending == 0 {
            return Ok(0);
        }
        let now = self.timestamp_source.now_timestamp_seconds();
        let mut connection = self.pool.acquire().await?;

        refuse_unsettled_directives(&mut connection, None, detail, now).await
    }

    async fn set_session_orchestration_enabled(
        &self,
        session_id: &str,
        is_enabled: bool,
    ) -> Result<Option<u64>, DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();
        let mut transaction = begin_write(&self.pool, "switch session orchestration").await?;
        let switched = sqlx::query!(
            r"
UPDATE session_orchestration
SET is_enabled = ?1,
    is_automatic_turn_enabled = ?1,
    switched_on_at = CASE WHEN ?1 = 1 THEN ?2 ELSE switched_on_at END
WHERE session_id = ?3 AND is_enabled != ?1
",
            is_enabled,
            now,
            session_id
        )
        .execute(&mut *transaction)
        .await?
        .rows_affected()
            > 0;
        let refused = match (switched, is_enabled) {
            (false, _) => return Ok(None),
            (true, true) => 0,
            (true, false) => {
                refuse_unsettled_directives(
                    &mut transaction,
                    Some(session_id),
                    ORCHESTRATOR_OFF_REFUSAL,
                    now,
                )
                .await?
            }
        };
        transaction.commit().await?;

        Ok(Some(refused))
    }

    async fn awaits_automatic_turn(&self, session_id: &str) -> Result<bool, DbError> {
        let fresh_since = self
            .timestamp_source
            .now_timestamp_seconds()
            .saturating_sub(SessionOrchestration::AUTOMATIC_TURN_EVENT_MAX_AGE_SECONDS);
        let awaits = sqlx::query_scalar!(
            r#"
SELECT EXISTS (
    SELECT 1
    FROM session_orchestration o
    WHERE o.session_id = ?
        AND o.is_enabled = 1
        AND o.is_automatic_turn_enabled = 1
        AND NOT EXISTS (
            SELECT 1
            FROM session_orchestration_automatic_turn queued
            WHERE queued.session_id = o.session_id AND queued.state = 'queued'
        )
        AND EXISTS (
            SELECT 1
            FROM session_orchestration_event e
            WHERE e.session_id = o.session_id AND e.claimed_batch_id IS NULL
                AND e.created_at > ?
        )
) AS "awaits!: bool"
"#,
            session_id,
            fresh_since
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(awaits)
    }

    async fn claim_automatic_turn(
        &self,
        session_id: &str,
        batch_id: &str,
    ) -> Result<AutomaticTurnClaim, DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();
        let mut transaction = begin_write(&self.pool, "claim automatic turn").await?;
        let Some(row) = sqlx::query!(
            r#"
SELECT
    o.automatic_turn_count AS "count!: i64",
    o.is_automatic_turn_stop_announced AS "is_announced!: bool",
    o.provider_call_pool_limit - o.provider_call_allotted_count AS "left!: i64",
    EXISTS (
        SELECT 1
        FROM session_orchestration_automatic_turn queued
        WHERE queued.session_id = o.session_id AND queued.state = 'queued'
    ) AS "is_queued!: bool"
FROM session_orchestration o
WHERE o.session_id = ? AND o.is_enabled = 1 AND o.is_automatic_turn_enabled = 1
"#,
            session_id
        )
        .fetch_optional(&mut *transaction)
        .await?
        else {
            return Ok(AutomaticTurnClaim::Nothing);
        };
        let limit = i64::from(SessionOrchestration::AUTOMATIC_TURN_EVENTS);
        let rows = sqlx::query!(
            r#"
SELECT
    id AS "id!: i64",
    kind AS "kind!: String",
    graph_id AS "graph_id!: String",
    node_id AS "node_id!: String",
    excerpt AS "excerpt!: String"
FROM (
    SELECT id, kind, graph_id, node_id, excerpt
    FROM session_orchestration_event
    WHERE session_id = ? AND claimed_batch_id IS NULL
    ORDER BY id DESC
    LIMIT ?
)
ORDER BY id
"#,
            session_id,
            limit
        )
        .fetch_all(&mut *transaction)
        .await?;
        let (events, _) = parsed_events(
            rows.into_iter()
                .map(|row| (row.id, row.kind, row.graph_id, row.node_id, row.excerpt)),
        );
        if row.is_queued || events.is_empty() {
            return Ok(AutomaticTurnClaim::Nothing);
        }
        let count = u64::try_from(row.count).unwrap_or_default();
        let left = u64::try_from(row.left).unwrap_or_default();
        if let Some(stopped) = Self::stopped_automatic_turn(count, left, row.is_announced) {
            // Said once until the user writes again.
            sqlx::query!(
                "UPDATE session_orchestration SET is_automatic_turn_stop_announced = 1 WHERE \
                 session_id = ?",
                session_id
            )
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;

            return Ok(stopped);
        }
        Self::queue_automatic_turn_in(&mut transaction, session_id, batch_id, &events, now).await?;
        transaction.commit().await?;

        Ok(AutomaticTurnClaim::Claimed {
            events,
            ordinal: count + 1,
        })
    }

    async fn automatic_turn_events(
        &self,
        session_id: &str,
        batch_id: &str,
    ) -> Result<Vec<OrchestrationEventRecord>, DbError> {
        let rows = sqlx::query!(
            r#"
SELECT
    e.id AS "id!: i64",
    e.kind AS "kind!: String",
    e.graph_id AS "graph_id!: String",
    e.node_id AS "node_id!: String",
    e.excerpt AS "excerpt!: String"
FROM session_orchestration_event e
JOIN session_orchestration_automatic_turn turn ON turn.batch_id = e.claimed_batch_id
WHERE e.session_id = ? AND turn.batch_id = ? AND turn.state = 'queued'
ORDER BY e.id
"#,
            session_id,
            batch_id
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(parsed_events(
            rows.into_iter()
                .map(|row| (row.id, row.kind, row.graph_id, row.node_id, row.excerpt)),
        )
        .0)
    }

    async fn settle_automatic_turn(
        &self,
        session_id: &str,
        batch_id: &str,
    ) -> Result<bool, DbError> {
        let mut transaction = begin_write(&self.pool, "settle automatic turn").await?;
        let turn = sqlx::query!(
            r#"
SELECT
    EXISTS (
        SELECT 1
        FROM session_orchestration_directive
        WHERE batch_id = ? AND session_id = ? AND state IN ('applied', 'confirmed')
    ) AS "is_applied!: bool",
    EXISTS (
        SELECT 1
        FROM session_orchestration_automatic_turn
        WHERE batch_id = ? AND session_id = ? AND state = 'finished'
    ) AS "is_finished!: bool"
"#,
            batch_id,
            session_id,
            batch_id,
            session_id
        )
        .fetch_one(&mut *transaction)
        .await?;
        let uncounted = turn.is_finished
            && !turn.is_applied
            && uncount_automatic_turn(&mut transaction, session_id, batch_id).await?;
        transaction.commit().await?;

        Ok(uncounted)
    }

    async fn release_automatic_turn(
        &self,
        session_id: &str,
        batch_id: &str,
        release: AutomaticTurnRelease,
    ) -> Result<bool, DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();
        let mut transaction = begin_write(&self.pool, "release automatic turn").await?;
        let released = sqlx::query!(
            r"
UPDATE session_orchestration_automatic_turn
SET state = 'released', ended_at = ?
WHERE batch_id = ? AND session_id = ? AND state = 'queued'
",
            now,
            batch_id,
            session_id
        )
        .execute(&mut *transaction)
        .await?
        .rows_affected()
            == 1;
        if released && release == AutomaticTurnRelease::Abandoned {
            uncount_automatic_turn(&mut transaction, session_id, batch_id).await?;
        }
        transaction.commit().await?;

        Ok(released)
    }

    async fn release_unfinished_automatic_turns(&self) -> Result<u64, DbError> {
        // A read first, so a start with nothing left behind writes nothing.
        let queued = sqlx::query!(
            r#"
SELECT batch_id AS "batch_id!: String", session_id AS "session_id!: String"
FROM session_orchestration_automatic_turn
WHERE state = 'queued'
"#
        )
        .fetch_all(&self.pool)
        .await?;
        let mut released = 0;
        for turn in queued {
            released += u64::from(
                self.release_automatic_turn(
                    &turn.session_id,
                    &turn.batch_id,
                    AutomaticTurnRelease::Abandoned,
                )
                .await?,
            );
        }

        Ok(released)
    }

    async fn claim_read_only_announcement(&self, session_id: &str) -> Result<bool, DbError> {
        let claimed = sqlx::query!(
            r"
UPDATE session_orchestration
SET is_read_only_announced = 1
WHERE session_id = ? AND is_read_only_announced = 0
",
            session_id
        )
        .execute(&self.pool)
        .await?;

        Ok(claimed.rows_affected() == 1)
    }

    async fn reset_automatic_turns(&self, session_id: &str) -> Result<(), DbError> {
        let mut transaction = begin_write(&self.pool, "reset automatic turns").await?;
        sqlx::query!(
            r"
UPDATE session_orchestration
SET automatic_turn_count = 0, is_automatic_turn_stop_announced = 0
WHERE session_id = ? AND (automatic_turn_count > 0 OR is_automatic_turn_stop_announced = 1)
",
            session_id
        )
        .execute(&mut *transaction)
        .await?;
        // The count is zero now, so no earlier turn may give one back.
        sqlx::query!(
            r"
UPDATE session_orchestration_automatic_turn
SET is_counted = 0
WHERE session_id = ? AND is_counted = 1
",
            session_id
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(())
    }
}

/// The events of `rows`, as `(id, kind, graph, node, excerpt)`, with how
/// many were left out: a row of a kind this version does not know must not
/// take every later brief away, so it is skipped with a warning and stays
/// where it is for a version that knows it.
fn parsed_events(
    rows: impl IntoIterator<Item = (i64, String, String, String, String)>,
) -> (Vec<OrchestrationEventRecord>, u64) {
    let mut skipped = 0;
    let events = rows
        .into_iter()
        .filter_map(|(id, kind, graph_id, node_id, excerpt)| {
            match OrchestrationEventKind::parse(&kind) {
                Ok(kind) => Some(OrchestrationEventRecord {
                    excerpt,
                    graph_id,
                    id,
                    kind,
                    node_id,
                }),
                Err(error) => {
                    tracing::warn!(%error, "an orchestration event could not be read");
                    skipped += 1;

                    None
                }
            }
        })
        .collect();

    (events, skipped)
}
