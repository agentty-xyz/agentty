//! The draft pull requests the host opens for node worktrees, and each
//! session's decision about publishing them.
//!
//! Every transition names the generation the caller read and is a
//! compare-and-set on its stored state and commits, so a host that restarts
//! between two steps finds where it stood and repeats no step, and a late
//! answer about an earlier generation changes nothing: an intent replaces
//! only the intent it read, a push is recorded only for the commit the host
//! intended, a lookup is recorded only after the push, and a merged or
//! closed generation is never opened again.

use std::sync::Arc;

use ag_session::{
    CommitIdentity, ForgeKind, NodePullRequest, NodePullRequestState, SessionId,
    SessionNodePublish, TaskWorktreeId,
};
use async_trait::async_trait;
use sqlx::SqlitePool;

use crate::{DbError, TimestampSource};

/// Characters of a commit identity's name or email the store keeps at most.
pub const COMMIT_IDENTITY_MAX_CHARS: usize = 256;

/// Characters a stored problem keeps at most.
pub const NODE_PUBLISH_PROBLEM_MAX_CHARS: usize = 300;

/// Characters a stored pull request title keeps at most.
pub const NODE_PULL_REQUEST_TITLE_MAX_CHARS: usize = 256;

/// Characters a stored pull request address keeps at most.
pub const NODE_PULL_REQUEST_URL_MAX_CHARS: usize = 2_048;

/// Characters a stored pull request identity, such as `#12`, keeps at most.
pub const NODE_PULL_REQUEST_DISPLAY_ID_MAX_CHARS: usize = 64;

/// Characters a stored summary of a pull request's checks keeps at most.
pub const NODE_PULL_REQUEST_STATUS_MAX_CHARS: usize = 300;

/// Keys a follow-up ledger keeps at most.
pub const NODE_FOLLOW_UP_KEYS_MAX: usize = 64;

/// Characters each key of a follow-up ledger keeps at most.
pub const NODE_FOLLOW_UP_KEY_MAX_CHARS: usize = 128;

/// The host's decision to push one node worktree's commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodePublishIntent {
    /// Worktree whose branch is published.
    pub worktree: TaskWorktreeId,
    /// The generation the intent is for: 1 for the first attempt at the
    /// node, one more than a merged or closed one for the next.
    pub generation: u32,
    /// Graph of the worktree's owner node.
    pub graph_id: String,
    /// The worktree's top-level node.
    pub node_id: String,
    /// Remote the branch is pushed to.
    pub remote_name: String,
    /// Remote branch carrying the commit.
    pub head_branch: String,
    /// Branch the pull request asks to merge into.
    pub base_branch: String,
    /// Worktree whose pull request this one stacks on, if any.
    pub base_worktree: Option<TaskWorktreeId>,
    /// Commit the host decided to push.
    pub intended_commit: String,
}

/// The pull request a lookup found, or a create opened, for a pushed node
/// worktree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodePullRequestFound {
    /// The forge's identity of the pull request, such as `#12`.
    pub display_id: String,
    /// Forge that hosts it.
    pub forge_kind: ForgeKind,
    /// Its address.
    pub web_url: String,
    /// Its title.
    pub title: String,
    /// Whether the forge shows it as a draft.
    pub is_draft: bool,
}

/// What the host last read about an open node pull request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodePullRequestStatus {
    /// Whether the forge shows it as a draft.
    pub is_draft: bool,
    /// The pushed commit the reading describes; the status is stored only
    /// while the record still holds it.
    pub pushed_commit: Option<String>,
    /// When the host read it, in seconds since the Unix epoch.
    pub refreshed_at: i64,
    /// The host's summary of its checks, at most
    /// [`NODE_PULL_REQUEST_STATUS_MAX_CHARS`] characters.
    pub status_summary: Option<String>,
}

/// What the host did about one generation's checks: how many fixes it
/// started and which findings it already handled.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NodeFollowUpLedger {
    /// Fixes started for this generation.
    pub fix_attempt_count: u32,
    /// Keys of the findings already handled, at most
    /// [`NODE_FOLLOW_UP_KEYS_MAX`] of at most
    /// [`NODE_FOLLOW_UP_KEY_MAX_CHARS`] characters each.
    pub handled_keys: Vec<String>,
}

/// Whether a transition applied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodePublishTransition {
    /// The record moved.
    Applied,
    /// The latest generation was not where the transition starts, and
    /// stays as it was: in this state, or missing.
    Refused(Option<NodePullRequestState>),
}

/// Node pull request records and publish decisions.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
#[async_trait]
pub trait NodePullRequestRepository: Send + Sync {
    /// Loads the latest generation of `worktree`'s record, if any.
    async fn load_node_pull_request(
        &self,
        worktree: &TaskWorktreeId,
    ) -> Result<Option<NodePullRequest>, DbError>;

    /// Loads generation `generation` of `worktree`'s record, if it exists,
    /// such as the one before the latest, whose intent its successor may
    /// have to resolve.
    async fn load_node_pull_request_generation(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
    ) -> Result<Option<NodePullRequest>, DbError>;

    /// Lists the pull request of every generation of `worktree`'s record
    /// that has one, as its generation and display id, oldest generation
    /// first, so a lookup can tell an earlier generation's pull request from
    /// the latest one's.
    async fn list_node_pull_request_display_ids(
        &self,
        worktree: &TaskWorktreeId,
    ) -> Result<Vec<(u32, String)>, DbError>;

    /// Lists the latest generation of each worktree's record of
    /// `session_id`, oldest first.
    async fn list_node_pull_requests(
        &self,
        session_id: &str,
    ) -> Result<Vec<NodePullRequest>, DbError>;

    /// Records `intent`. With `previous_intent` `None`, it starts
    /// `intent.generation` in `publishing`: generation 1 when no record
    /// exists, or the one after a merged or closed latest generation, whose
    /// `pushed_commit` it carries forward as what the remote branch is
    /// expected to hold. Otherwise it records a new intended commit for that
    /// generation while it is publishing, pushed, or open and still intends
    /// `previous_intent`, which pushes it again in its state. Clears any
    /// problem. Refuses everything else, such as an intent read before
    /// another replaced it, or a merged or closed generation.
    async fn begin_node_publish(
        &self,
        intent: &NodePublishIntent,
        previous_intent: Option<String>,
    ) -> Result<NodePublishTransition, DbError>;

    /// Records that the remote branch of `worktree` holds `pushed_commit`,
    /// only when `generation` is the one that intends exactly that commit:
    /// it moves `publishing` to `pushed` and keeps `pushed` or `open`, and
    /// clears any problem.
    async fn record_node_pushed(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        pushed_commit: &str,
    ) -> Result<NodePublishTransition, DbError>;

    /// Records the pull request a lookup found, or a create opened, for
    /// `generation` of `worktree`, moving `pushed` to `state`: `Open`, or
    /// `Merged` or `Closed` for one a lookup found already finished, which
    /// is then never opened again. Clears any problem.
    ///
    /// # Errors
    /// Returns [`DbError::InvalidData`] for another `state` and for a found
    /// pull request whose fields exceed their bounds.
    async fn record_node_pull_request_found(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        found: &NodePullRequestFound,
        state: NodePullRequestState,
    ) -> Result<NodePublishTransition, DbError>;

    /// Records that the forge merged or closed the open pull request of
    /// `generation` of `worktree`, moving `open` to `state`, which must be
    /// `Merged` or `Closed`.
    ///
    /// # Errors
    /// Returns [`DbError::InvalidData`] for any other `state`.
    async fn record_node_pull_request_finished(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        state: NodePullRequestState,
    ) -> Result<NodePublishTransition, DbError>;

    /// Stores `problem`, or clears it with `None`, on `generation` of
    /// `worktree` in any state while it is the latest. Returns whether it
    /// was stored.
    ///
    /// # Errors
    /// Returns [`DbError::InvalidData`] for a problem longer than
    /// [`NODE_PUBLISH_PROBLEM_MAX_CHARS`] characters.
    async fn record_node_publish_problem(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        problem: Option<String>,
    ) -> Result<bool, DbError>;

    /// Stores `status` on `generation` of `worktree` while it is the latest
    /// and open, still holds the status's pushed commit, and no later read
    /// was stored, so a slow poll never replaces what a newer one or a
    /// mark-ready wrote, nor describes a commit pushed since. Returns
    /// whether it was stored.
    ///
    /// # Errors
    /// Returns [`DbError::InvalidData`] for a summary longer than
    /// [`NODE_PULL_REQUEST_STATUS_MAX_CHARS`] characters.
    async fn record_node_pull_request_status(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        status: &NodePullRequestStatus,
    ) -> Result<bool, DbError>;

    /// Stores the forge stack `stack_number` that the pull request of
    /// `generation` of `worktree` was linked into, or clears it with `None`,
    /// while that generation is the latest and open, so a link answered
    /// after the pull request merged, closed, or gave way to a later
    /// generation changes nothing. Returns whether it was stored.
    ///
    /// # Errors
    /// Returns [`DbError::InvalidData`] for a stack number that is 0 or does
    /// not fit a signed 64-bit integer.
    async fn record_node_pull_request_stack(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        stack_number: Option<u64>,
    ) -> Result<bool, DbError>;

    /// Loads the follow-up ledger of `generation` of `worktree`, if that
    /// generation exists.
    ///
    /// # Errors
    /// Returns [`DbError::InvalidData`] when the stored keys are not a JSON
    /// array of strings.
    async fn load_node_follow_up(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
    ) -> Result<Option<NodeFollowUpLedger>, DbError>;

    /// Replaces the follow-up ledger of `generation` of `worktree` with
    /// `next` only while that generation is open and still holds exactly
    /// `previous`, so of two callers that read the same ledger only one
    /// moves it. Returns whether it was stored: `false` means either that
    /// another caller moved the ledger first, or that `generation` is
    /// missing, not the latest, or no longer open. Before retrying, a
    /// caller reloads the ledger with
    /// [`NodePullRequestRepository::load_node_follow_up`] and the record's
    /// state, so it never retries against a merged or closed record.
    ///
    /// # Errors
    /// Returns [`DbError::InvalidData`] when `next` holds more than
    /// [`NODE_FOLLOW_UP_KEYS_MAX`] keys or a key longer than
    /// [`NODE_FOLLOW_UP_KEY_MAX_CHARS`] characters.
    async fn record_node_follow_up(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        previous: &NodeFollowUpLedger,
        next: &NodeFollowUpLedger,
    ) -> Result<bool, DbError>;

    /// Loads what the user of `session_id` decided about publishing, if
    /// they decided.
    async fn load_session_node_publish(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionNodePublish>, DbError>;

    /// Stores the user's decision, replacing an earlier one.
    async fn record_session_node_publish(
        &self,
        decision: &SessionNodePublish,
    ) -> Result<(), DbError>;
}

/// `SQLite` implementation of [`NodePullRequestRepository`].
pub(crate) struct SqliteNodePullRequestRepository {
    pool: SqlitePool,
    timestamp_source: Arc<dyn TimestampSource>,
}

impl SqliteNodePullRequestRepository {
    /// Creates a node pull request repository backed by `pool`.
    pub(crate) fn new(pool: SqlitePool, timestamp_source: Arc<dyn TimestampSource>) -> Self {
        Self {
            pool,
            timestamp_source,
        }
    }

    /// Applies an update that moved `rows` records, or reports where the
    /// latest generation stands.
    async fn transition(
        &self,
        worktree: &TaskWorktreeId,
        rows: u64,
    ) -> Result<NodePublishTransition, DbError> {
        if rows == 1 {
            return Ok(NodePublishTransition::Applied);
        }

        Ok(NodePublishTransition::Refused(
            self.load_node_pull_request(worktree)
                .await?
                .map(|record| record.state),
        ))
    }

    /// Starts `intent.generation` in `publishing`, carrying the previous
    /// generation's pushed commit forward, when it is 1 with no record or
    /// follows a merged or closed latest generation.
    async fn insert_generation(&self, intent: &NodePublishIntent) -> Result<u64, DbError> {
        check_intent(intent)?;
        let now = self.timestamp_source.now_timestamp_seconds();
        let session_id = intent.worktree.session_id.as_str();
        let worktree_id = intent.worktree.worktree_id.as_str();
        let base_worktree_id = intent
            .base_worktree
            .as_ref()
            .map(|base| base.worktree_id.as_str());
        let generation = i64::from(intent.generation);
        let rows = sqlx::query!(
            r"
INSERT INTO node_pull_request (
    session_id, worktree_id, generation, graph_id, node_id, state, remote_name,
    head_branch, base_branch, base_worktree_id, intended_commit, pushed_commit,
    created_at, updated_at
)
SELECT ?, ?, ?, ?, ?, 'publishing', ?, ?, ?, ?, ?,
    (
        SELECT pushed_commit FROM node_pull_request
        WHERE session_id = ? AND worktree_id = ? AND generation = ? - 1
    ),
    ?, ?
WHERE COALESCE(
    (SELECT MAX(generation) FROM node_pull_request WHERE session_id = ? AND worktree_id = ?),
    0
) = ? - 1
    AND NOT EXISTS (
        SELECT 1 FROM node_pull_request
        WHERE session_id = ? AND worktree_id = ? AND state NOT IN ('merged', 'closed')
    )
",
            session_id,
            worktree_id,
            generation,
            intent.graph_id,
            intent.node_id,
            intent.remote_name,
            intent.head_branch,
            intent.base_branch,
            base_worktree_id,
            intent.intended_commit,
            session_id,
            worktree_id,
            generation,
            now,
            now,
            session_id,
            worktree_id,
            generation,
            session_id,
            worktree_id
        )
        .execute(&self.pool)
        .await?
        .rows_affected();

        Ok(rows)
    }
}

/// Refuses an intent that stacks on another session's work.
fn check_intent(intent: &NodePublishIntent) -> Result<(), DbError> {
    if intent
        .base_worktree
        .as_ref()
        .is_some_and(|base| base.session_id != intent.worktree.session_id)
    {
        return Err(invalid(
            "a pull request stacks only on its own session's work",
        ));
    }

    Ok(())
}

/// Whether Git strips `character` from the ends of a name or an email.
fn is_git_crud(character: char) -> bool {
    character <= ' ' || ".,:;<>\"\\'".contains(character)
}

/// Refuses an identity Git would not write as given: an empty part, a
/// part longer than [`COMMIT_IDENTITY_MAX_CHARS`] characters, a control
/// character, or an angle bracket, which ends a name or an email, or an
/// end Git strips, such as a trailing full stop.
fn check_identity(identity: &CommitIdentity) -> Result<(), DbError> {
    for part in [&identity.name, &identity.email] {
        let plain = !part.trim().is_empty()
            && part.trim() == part
            && !part.starts_with(is_git_crud)
            && !part.ends_with(is_git_crud)
            && part.chars().count() <= COMMIT_IDENTITY_MAX_CHARS
            && !part
                .chars()
                .any(|character| character.is_control() || "<>".contains(character));
        if !plain {
            return Err(invalid("a commit identity is a plain name and email"));
        }
    }

    Ok(())
}

/// The state as the table stores it.
fn state_str(state: NodePullRequestState) -> &'static str {
    match state {
        NodePullRequestState::Publishing => "publishing",
        NodePullRequestState::Pushed => "pushed",
        NodePullRequestState::Open => "open",
        NodePullRequestState::Merged => "merged",
        NodePullRequestState::Closed => "closed",
    }
}

/// Reads a stored state.
fn parse_state(state: &str) -> Result<NodePullRequestState, DbError> {
    Ok(match state {
        "publishing" => NodePullRequestState::Publishing,
        "pushed" => NodePullRequestState::Pushed,
        "open" => NodePullRequestState::Open,
        "merged" => NodePullRequestState::Merged,
        "closed" => NodePullRequestState::Closed,
        _ => return Err(invalid("unknown state")),
    })
}

fn invalid(reason: &str) -> DbError {
    DbError::InvalidData {
        entity: "node pull request",
        reason: reason.to_string(),
    }
}

/// Refuses `value` longer than `max_chars` characters, named `field`.
fn check_bound(field: &str, value: &str, max_chars: usize) -> Result<(), DbError> {
    if value.chars().count() > max_chars {
        return Err(invalid(&format!(
            "the {field} is longer than {max_chars} characters"
        )));
    }

    Ok(())
}

/// Refuses a ledger with too many or too long keys.
fn check_ledger(ledger: &NodeFollowUpLedger) -> Result<(), DbError> {
    if ledger.handled_keys.len() > NODE_FOLLOW_UP_KEYS_MAX {
        return Err(invalid(&format!(
            "the follow-up holds more than {NODE_FOLLOW_UP_KEYS_MAX} keys"
        )));
    }
    for key in &ledger.handled_keys {
        check_bound("follow-up key", key, NODE_FOLLOW_UP_KEY_MAX_CHARS)?;
    }

    Ok(())
}

/// Writes a ledger's keys as the JSON array the table stores.
///
/// [`NodePullRequestRepository::record_node_follow_up`] is the only writer
/// of `handled_keys`, and it stores this canonical `serde_json` output,
/// which the column's default `[]` matches, so its compare-and-set can
/// compare the stored text.
fn handled_keys_json(ledger: &NodeFollowUpLedger) -> String {
    serde_json::Value::from(ledger.handled_keys.clone()).to_string()
}

/// One stored follow-up ledger's columns.
struct NodeFollowUpRow {
    fix_attempt_count: i64,
    handled_keys: String,
}

impl NodeFollowUpRow {
    fn into_ledger(self) -> Result<NodeFollowUpLedger, DbError> {
        let handled_keys = serde_json::from_str(&self.handled_keys).map_err(|error| {
            invalid(&format!(
                "the follow-up keys are not a JSON array of strings: {error}"
            ))
        })?;

        // The table admits no negative count.
        Ok(NodeFollowUpLedger {
            fix_attempt_count: u32::try_from(self.fix_attempt_count).unwrap_or(u32::MAX),
            handled_keys,
        })
    }
}

/// One stored record's columns.
struct NodePullRequestRow {
    session_id: String,
    worktree_id: String,
    generation: i64,
    graph_id: String,
    node_id: String,
    state: String,
    problem: Option<String>,
    remote_name: String,
    head_branch: String,
    base_branch: String,
    base_worktree_id: Option<String>,
    intended_commit: Option<String>,
    pushed_commit: Option<String>,
    display_id: Option<String>,
    forge_kind: Option<String>,
    web_url: Option<String>,
    title: Option<String>,
    status_summary: Option<String>,
    is_draft: bool,
    stack_number: Option<i64>,
    last_refreshed_at: Option<i64>,
    created_at: i64,
    updated_at: i64,
}

impl NodePullRequestRow {
    fn into_record(self) -> Result<NodePullRequest, DbError> {
        let session_id = SessionId::from(self.session_id.as_str());
        // The table admits only known forges, positive stack numbers, and
        // generations from 1.
        let forge_kind = self
            .forge_kind
            .as_deref()
            .and_then(|kind| kind.parse::<ForgeKind>().ok());
        let stack_number = self.stack_number.map(i64::unsigned_abs);
        let generation = u32::try_from(self.generation).unwrap_or(u32::MAX);

        Ok(NodePullRequest {
            worktree: TaskWorktreeId {
                session_id: session_id.clone(),
                worktree_id: self.worktree_id,
            },
            generation,
            graph_id: self.graph_id,
            node_id: self.node_id,
            state: parse_state(&self.state)?,
            problem: self.problem,
            remote_name: self.remote_name,
            head_branch: self.head_branch,
            base_branch: self.base_branch,
            base_worktree: self.base_worktree_id.map(|worktree_id| TaskWorktreeId {
                session_id,
                worktree_id,
            }),
            intended_commit: self.intended_commit,
            pushed_commit: self.pushed_commit,
            display_id: self.display_id,
            forge_kind,
            web_url: self.web_url,
            title: self.title,
            status_summary: self.status_summary,
            is_draft: self.is_draft,
            stack_number,
            last_refreshed_at: self.last_refreshed_at,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

#[async_trait]
impl NodePullRequestRepository for SqliteNodePullRequestRepository {
    async fn load_node_pull_request(
        &self,
        worktree: &TaskWorktreeId,
    ) -> Result<Option<NodePullRequest>, DbError> {
        let session_id = worktree.session_id.as_str();
        let row = sqlx::query_as!(
            NodePullRequestRow,
            r#"
SELECT
    session_id, worktree_id, generation, graph_id, node_id, state, problem,
    remote_name, head_branch, base_branch, base_worktree_id, intended_commit,
    pushed_commit, display_id, forge_kind, web_url, title, status_summary,
    is_draft AS "is_draft!: bool", stack_number, last_refreshed_at,
    created_at, updated_at
FROM node_pull_request
WHERE session_id = ? AND worktree_id = ?
ORDER BY generation DESC
LIMIT 1
"#,
            session_id,
            worktree.worktree_id
        )
        .fetch_optional(&self.pool)
        .await?;

        row.map(NodePullRequestRow::into_record).transpose()
    }

    async fn load_node_pull_request_generation(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
    ) -> Result<Option<NodePullRequest>, DbError> {
        let session_id = worktree.session_id.as_str();
        let generation = i64::from(generation);
        let row = sqlx::query_as!(
            NodePullRequestRow,
            r#"
SELECT
    session_id, worktree_id, generation, graph_id, node_id, state, problem,
    remote_name, head_branch, base_branch, base_worktree_id, intended_commit,
    pushed_commit, display_id, forge_kind, web_url, title, status_summary,
    is_draft AS "is_draft!: bool", stack_number, last_refreshed_at,
    created_at, updated_at
FROM node_pull_request
WHERE session_id = ? AND worktree_id = ? AND generation = ?
"#,
            session_id,
            worktree.worktree_id,
            generation
        )
        .fetch_optional(&self.pool)
        .await?;

        row.map(NodePullRequestRow::into_record).transpose()
    }

    async fn list_node_pull_request_display_ids(
        &self,
        worktree: &TaskWorktreeId,
    ) -> Result<Vec<(u32, String)>, DbError> {
        let session_id = worktree.session_id.as_str();
        let rows = sqlx::query!(
            r#"
SELECT generation, display_id AS "display_id!"
FROM node_pull_request
WHERE session_id = ? AND worktree_id = ? AND display_id IS NOT NULL
ORDER BY generation
"#,
            session_id,
            worktree.worktree_id
        )
        .fetch_all(&self.pool)
        .await?;

        // The table admits generations from 1.
        Ok(rows
            .into_iter()
            .map(|row| {
                (
                    u32::try_from(row.generation).unwrap_or(u32::MAX),
                    row.display_id,
                )
            })
            .collect())
    }

    async fn list_node_pull_requests(
        &self,
        session_id: &str,
    ) -> Result<Vec<NodePullRequest>, DbError> {
        sqlx::query_as!(
            NodePullRequestRow,
            r#"
SELECT
    session_id, worktree_id, generation, graph_id, node_id, state, problem,
    remote_name, head_branch, base_branch, base_worktree_id, intended_commit,
    pushed_commit, display_id, forge_kind, web_url, title, status_summary,
    is_draft AS "is_draft!: bool", stack_number, last_refreshed_at,
    created_at, updated_at
FROM node_pull_request AS record
WHERE session_id = ?
    AND generation = (
        SELECT MAX(generation) FROM node_pull_request AS later
        WHERE later.session_id = record.session_id AND later.worktree_id = record.worktree_id
    )
ORDER BY created_at, worktree_id
"#,
            session_id
        )
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(NodePullRequestRow::into_record)
        .collect()
    }

    async fn begin_node_publish(
        &self,
        intent: &NodePublishIntent,
        previous_intent: Option<String>,
    ) -> Result<NodePublishTransition, DbError> {
        let Some(previous_intent) = previous_intent else {
            let rows = self.insert_generation(intent).await?;

            return self.transition(&intent.worktree, rows).await;
        };
        check_intent(intent)?;
        let now = self.timestamp_source.now_timestamp_seconds();
        let session_id = intent.worktree.session_id.as_str();
        let base_worktree_id = intent
            .base_worktree
            .as_ref()
            .map(|base| base.worktree_id.as_str());
        let generation = i64::from(intent.generation);
        let rows = sqlx::query!(
            r"
UPDATE node_pull_request
SET remote_name = ?, head_branch = ?, base_branch = ?, base_worktree_id = ?,
    intended_commit = ?, problem = NULL, updated_at = ?
WHERE session_id = ? AND worktree_id = ? AND generation = ?
    AND state IN ('publishing', 'pushed', 'open')
    AND intended_commit = ?
",
            intent.remote_name,
            intent.head_branch,
            intent.base_branch,
            base_worktree_id,
            intent.intended_commit,
            now,
            session_id,
            intent.worktree.worktree_id,
            generation,
            previous_intent
        )
        .execute(&self.pool)
        .await?
        .rows_affected();

        self.transition(&intent.worktree, rows).await
    }

    async fn record_node_pushed(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        pushed_commit: &str,
    ) -> Result<NodePublishTransition, DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();
        let session_id = worktree.session_id.as_str();
        let generation = i64::from(generation);
        let rows = sqlx::query!(
            r"
UPDATE node_pull_request
SET state = CASE WHEN state = 'publishing' THEN 'pushed' ELSE state END,
    pushed_commit = ?, problem = NULL, updated_at = ?
WHERE session_id = ? AND worktree_id = ? AND generation = ?
    AND state IN ('publishing', 'pushed', 'open')
    AND intended_commit = ?
",
            pushed_commit,
            now,
            session_id,
            worktree.worktree_id,
            generation,
            pushed_commit
        )
        .execute(&self.pool)
        .await?
        .rows_affected();

        self.transition(worktree, rows).await
    }

    async fn record_node_pull_request_found(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        found: &NodePullRequestFound,
        state: NodePullRequestState,
    ) -> Result<NodePublishTransition, DbError> {
        if !matches!(
            state,
            NodePullRequestState::Open
                | NodePullRequestState::Merged
                | NodePullRequestState::Closed
        ) {
            return Err(invalid("a found pull request is open, merged, or closed"));
        }
        check_bound("title", &found.title, NODE_PULL_REQUEST_TITLE_MAX_CHARS)?;
        check_bound("address", &found.web_url, NODE_PULL_REQUEST_URL_MAX_CHARS)?;
        check_bound(
            "identity",
            &found.display_id,
            NODE_PULL_REQUEST_DISPLAY_ID_MAX_CHARS,
        )?;
        let now = self.timestamp_source.now_timestamp_seconds();
        let session_id = worktree.session_id.as_str();
        let forge_kind = found.forge_kind.as_str();
        let state = state_str(state);
        let generation = i64::from(generation);
        let rows = sqlx::query!(
            r"
UPDATE node_pull_request
SET state = ?, display_id = ?, forge_kind = ?, web_url = ?, title = ?,
    is_draft = ?, problem = NULL, last_refreshed_at = ?, updated_at = ?
WHERE session_id = ? AND worktree_id = ? AND generation = ?
    AND state = 'pushed'
",
            state,
            found.display_id,
            forge_kind,
            found.web_url,
            found.title,
            found.is_draft,
            now,
            now,
            session_id,
            worktree.worktree_id,
            generation
        )
        .execute(&self.pool)
        .await?
        .rows_affected();

        self.transition(worktree, rows).await
    }

    async fn record_node_pull_request_finished(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        state: NodePullRequestState,
    ) -> Result<NodePublishTransition, DbError> {
        if !state.is_final() {
            return Err(invalid("a pull request finishes merged or closed"));
        }
        let now = self.timestamp_source.now_timestamp_seconds();
        let session_id = worktree.session_id.as_str();
        let state = state_str(state);
        let generation = i64::from(generation);
        let rows = sqlx::query!(
            r"
UPDATE node_pull_request
SET state = ?, last_refreshed_at = ?, updated_at = ?
WHERE session_id = ? AND worktree_id = ? AND generation = ?
    AND state = 'open'
",
            state,
            now,
            now,
            session_id,
            worktree.worktree_id,
            generation
        )
        .execute(&self.pool)
        .await?
        .rows_affected();

        self.transition(worktree, rows).await
    }

    async fn record_node_publish_problem(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        problem: Option<String>,
    ) -> Result<bool, DbError> {
        if let Some(problem) = &problem {
            check_bound("problem", problem, NODE_PUBLISH_PROBLEM_MAX_CHARS)?;
        }
        let now = self.timestamp_source.now_timestamp_seconds();
        let session_id = worktree.session_id.as_str();
        let generation = i64::from(generation);
        let rows = sqlx::query!(
            r"
UPDATE node_pull_request
SET problem = ?, updated_at = ?
WHERE session_id = ? AND worktree_id = ?
    AND generation = (
        SELECT MAX(generation) FROM node_pull_request
        WHERE session_id = ? AND worktree_id = ?
    )
    AND generation = ?
",
            problem,
            now,
            session_id,
            worktree.worktree_id,
            session_id,
            worktree.worktree_id,
            generation
        )
        .execute(&self.pool)
        .await?
        .rows_affected();

        Ok(rows == 1)
    }

    async fn record_node_pull_request_status(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        status: &NodePullRequestStatus,
    ) -> Result<bool, DbError> {
        if let Some(summary) = &status.status_summary {
            check_bound(
                "status summary",
                summary,
                NODE_PULL_REQUEST_STATUS_MAX_CHARS,
            )?;
        }
        let now = self.timestamp_source.now_timestamp_seconds();
        let session_id = worktree.session_id.as_str();
        let generation = i64::from(generation);
        let rows = sqlx::query!(
            r"
UPDATE node_pull_request
SET is_draft = ?, last_refreshed_at = ?, status_summary = ?, updated_at = ?
WHERE session_id = ? AND worktree_id = ? AND generation = ? AND state = 'open'
    AND pushed_commit IS ?
    AND (last_refreshed_at IS NULL OR last_refreshed_at <= ?)
    AND generation = (
        SELECT MAX(generation) FROM node_pull_request
        WHERE session_id = ? AND worktree_id = ?
    )
",
            status.is_draft,
            status.refreshed_at,
            status.status_summary,
            now,
            session_id,
            worktree.worktree_id,
            generation,
            status.pushed_commit,
            status.refreshed_at,
            session_id,
            worktree.worktree_id
        )
        .execute(&self.pool)
        .await?
        .rows_affected();

        Ok(rows == 1)
    }

    async fn record_node_pull_request_stack(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        stack_number: Option<u64>,
    ) -> Result<bool, DbError> {
        let stack_number = stack_number
            .map(|number| {
                i64::try_from(number)
                    .ok()
                    .filter(|number| *number > 0)
                    .ok_or_else(|| invalid("a stack number is positive and fits 64 signed bits"))
            })
            .transpose()?;
        let now = self.timestamp_source.now_timestamp_seconds();
        let session_id = worktree.session_id.as_str();
        let generation = i64::from(generation);
        let rows = sqlx::query!(
            r"
UPDATE node_pull_request
SET stack_number = ?, updated_at = ?
WHERE session_id = ? AND worktree_id = ? AND generation = ? AND state = 'open'
    AND generation = (
        SELECT MAX(generation) FROM node_pull_request
        WHERE session_id = ? AND worktree_id = ?
    )
",
            stack_number,
            now,
            session_id,
            worktree.worktree_id,
            generation,
            session_id,
            worktree.worktree_id
        )
        .execute(&self.pool)
        .await?
        .rows_affected();

        Ok(rows == 1)
    }

    async fn load_node_follow_up(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
    ) -> Result<Option<NodeFollowUpLedger>, DbError> {
        let session_id = worktree.session_id.as_str();
        let generation = i64::from(generation);
        let row = sqlx::query_as!(
            NodeFollowUpRow,
            r"
SELECT fix_attempt_count, handled_keys
FROM node_pull_request
WHERE session_id = ? AND worktree_id = ? AND generation = ?
",
            session_id,
            worktree.worktree_id,
            generation
        )
        .fetch_optional(&self.pool)
        .await?;

        row.map(NodeFollowUpRow::into_ledger).transpose()
    }

    async fn record_node_follow_up(
        &self,
        worktree: &TaskWorktreeId,
        generation: u32,
        previous: &NodeFollowUpLedger,
        next: &NodeFollowUpLedger,
    ) -> Result<bool, DbError> {
        check_ledger(next)?;
        let previous_keys = handled_keys_json(previous);
        let next_keys = handled_keys_json(next);
        let now = self.timestamp_source.now_timestamp_seconds();
        let session_id = worktree.session_id.as_str();
        let generation = i64::from(generation);
        let previous_count = i64::from(previous.fix_attempt_count);
        let next_count = i64::from(next.fix_attempt_count);
        let rows = sqlx::query!(
            r"
UPDATE node_pull_request
SET fix_attempt_count = ?, handled_keys = ?, updated_at = ?
WHERE session_id = ? AND worktree_id = ? AND generation = ? AND state = 'open'
    AND fix_attempt_count = ? AND handled_keys = ?
",
            next_count,
            next_keys,
            now,
            session_id,
            worktree.worktree_id,
            generation,
            previous_count,
            previous_keys
        )
        .execute(&self.pool)
        .await?
        .rows_affected();

        Ok(rows == 1)
    }

    async fn load_session_node_publish(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionNodePublish>, DbError> {
        let row = sqlx::query!(
            r#"
SELECT
    remote_name, repository_url, is_enabled AS "is_enabled!: bool",
    commit_name, commit_email, decided_at AS "decided_at!: i64"
FROM session_node_publish
WHERE session_id = ?
"#,
            session_id
        )
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|row| SessionNodePublish {
            session_id: SessionId::from(session_id),
            remote_name: row.remote_name,
            repository_url: row.repository_url,
            is_enabled: row.is_enabled,
            identity: row
                .commit_name
                .zip(row.commit_email)
                .map(|(name, email)| CommitIdentity { name, email }),
            decided_at: row.decided_at,
        }))
    }

    async fn record_session_node_publish(
        &self,
        decision: &SessionNodePublish,
    ) -> Result<(), DbError> {
        if let Some(identity) = &decision.identity {
            check_identity(identity)?;
        }
        let session_id = decision.session_id.as_str();
        let commit_name = decision
            .identity
            .as_ref()
            .map(|identity| identity.name.as_str());
        let commit_email = decision
            .identity
            .as_ref()
            .map(|identity| identity.email.as_str());
        sqlx::query!(
            r"
INSERT INTO session_node_publish (
    session_id, remote_name, repository_url, is_enabled, commit_name, commit_email,
    decided_at
)
VALUES (?, ?, ?, ?, ?, ?, ?)
ON CONFLICT (session_id) DO UPDATE SET
    remote_name = excluded.remote_name,
    repository_url = excluded.repository_url,
    is_enabled = excluded.is_enabled,
    commit_name = excluded.commit_name,
    commit_email = excluded.commit_email,
    decided_at = excluded.decided_at
",
            session_id,
            decision.remote_name,
            decision.repository_url,
            decision.is_enabled,
            commit_name,
            commit_email,
            decision.decided_at
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }
}

#[cfg(test)]
#[path = "node_pull_request_test.rs"]
mod tests;
