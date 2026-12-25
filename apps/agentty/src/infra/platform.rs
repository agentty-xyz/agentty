//! Agentty Platform boundary: device sign-in, account and service
//! discovery, instance registration, and the tasks of the platform's Sync
//! over version 1 of the platform's HTTP API.
//!
//! The client talks to whichever platform origin it is given. Every answer
//! is untrusted: text the terminal shows is stripped of control characters
//! and bounded, a task's milestone outside the contract is dropped, and
//! addresses Agentty opens or links to must be web or `WebSocket` URLs.
//! Access tokens, device codes, user codes, and Sync claims never appear in
//! `Debug` output. The only log is the task number of a dropped milestone,
//! never answer text or a secret.

use std::fmt;
use std::time::Duration;

use ag_contracts::{
    TaskContext, TaskContextDependency, TaskContextHumanInput, TaskContextLink, TaskMilestone,
};
use ag_protocol::is_hidden_character;
use async_trait::async_trait;
use reqwest::header::RETRY_AFTER;
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::domain::platform_sync;
use crate::domain::remote_url::{parse_page_url, parse_platform_url, parse_relay_url};

/// Platform origin used unless `--platform-url` names another.
pub const DEFAULT_PLATFORM_URL: &str = "https://platform.agentty.xyz";
/// Longest a platform request may take, connection included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Largest response body read from the platform, in bytes.
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// Longest login, instance name, or error message kept, in characters.
const MAX_TEXT_CHARS: usize = 128;
/// Longest Sync message shown in a session notice, in characters.
const MAX_SYNC_MESSAGE_CHARS: usize = 300;
/// Longest answer of a changed decision shown, in characters: the longest one
/// that Sync records.
const MAX_SYNC_ANSWER_CHARS: usize = 2000;
/// Longest user code accepted, in characters.
const MAX_USER_CODE_CHARS: usize = 32;
/// Polling interval used when the platform names none, as RFC 8628 says.
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Shortest polling interval honoured, so a platform cannot make Agentty
/// poll in a tight loop.
const MIN_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Longest polling interval honoured, so a sign-in stays responsive.
const MAX_POLL_INTERVAL: Duration = Duration::from_secs(60);
/// Longest a sign-in may stay open, whatever the platform says.
const MAX_EXPIRES_IN: Duration = Duration::from_secs(3600);
/// Characters in an instance identifier: a hexadecimal SHA-256 digest.
const INSTANCE_ID_CHARS: usize = 64;
/// Longest Sync project name accepted, in characters.
const MAX_SYNC_PROJECT_CHARS: usize = 100;
/// Longest Sync project repository shown, in characters.
const MAX_SYNC_REPOSITORY_CHARS: usize = 200;
/// Longest Sync human-input prompt shown in queue items, in characters.
const MAX_SYNC_WHAT_CHARS: usize = 200;
/// Longest Sync blocked reason kept in queue items, in characters.
const MAX_SYNC_REASON_CHARS: usize = 300;
/// Longest Sync queue kind or dependency state label, in characters.
const MAX_SYNC_LABEL_CHARS: usize = 40;
/// Longest Sync claim accepted, in characters.
const MAX_SYNC_CLAIM_CHARS: usize = 256;
/// Longest Sync task page kept, in characters.
const MAX_SYNC_URL_CHARS: usize = 2048;
/// Most other tasks in progress kept from one start answer.
const MAX_SYNC_IN_PROGRESS: usize = 20;

/// Calls one platform on behalf of this Agentty.
#[cfg_attr(test, mockall::automock)]
#[async_trait]
pub trait PlatformClient: Send + Sync {
    /// Starts a device sign-in that the user approves in a browser, naming
    /// this Agentty `client_name` there.
    ///
    /// # Errors
    /// Returns a [`PlatformError`] when the platform refuses or cannot be
    /// reached.
    async fn start_device_authorization(
        &self,
        client_name: &str,
    ) -> Result<DeviceAuthorization, PlatformError>;

    /// Asks once whether the user approved the sign-in of `device_code`.
    ///
    /// # Errors
    /// Returns [`PlatformError::AuthorizationPending`] or
    /// [`PlatformError::SlowDown`] while the user has not decided yet,
    /// [`PlatformError::AccessDenied`] or [`PlatformError::ExpiredToken`]
    /// when the sign-in ended without a token, and other variants when the
    /// platform fails.
    async fn poll_device_token(&self, device_code: &DeviceCode) -> Result<SignIn, PlatformError>;

    /// Reads the signed-in account and the services the platform offers it.
    ///
    /// # Errors
    /// Returns [`PlatformError::InvalidToken`] for a revoked or unknown
    /// token and [`PlatformError::Waitlisted`] for an account the platform
    /// does not admit yet.
    async fn account(&self, token: &AccessToken) -> Result<PlatformAccount, PlatformError>;

    /// Registers the instance `instance_id` under the account as `name`, or
    /// renames it. The platform's relay admits registered instances.
    ///
    /// # Errors
    /// Returns [`PlatformError::InstanceLimit`] when the account holds too
    /// many instances, and the account errors of [`Self::account`].
    async fn register_instance(
        &self,
        token: &AccessToken,
        instance_id: &str,
        name: &str,
    ) -> Result<RegisteredInstance, PlatformError>;

    /// Removes the instance `instance_id` from the account; succeeds when
    /// it was not registered, including when the platform answers `404`.
    ///
    /// # Errors
    /// Returns a [`PlatformError`] when the platform refuses or cannot be
    /// reached.
    async fn remove_instance(
        &self,
        token: &AccessToken,
        instance_id: &str,
    ) -> Result<(), PlatformError>;

    /// Revokes `token`.
    ///
    /// # Errors
    /// Returns a [`PlatformError`] when the platform refuses or cannot be
    /// reached.
    async fn revoke_token(&self, token: &AccessToken) -> Result<(), PlatformError>;

    /// Lists the Sync projects the account can choose from, owned and
    /// shared ones, in key order.
    ///
    /// # Errors
    /// Returns [`SyncError::SyncDisabled`] when the platform does not offer
    /// Sync to the account, and [`SyncError::Failed`] otherwise, including
    /// for an answer Agentty does not understand.
    async fn list_sync_projects(&self, token: &AccessToken) -> Result<SyncProjects, SyncError>;

    /// Reads the ready, in-progress, blocked, and owner-queue work items for
    /// `project`, optionally filtered to `repository`.
    ///
    /// # Errors
    /// Returns [`SyncError::ProjectUnavailable`] when the account has no such
    /// project, [`SyncError::SyncDisabled`] when the platform does not offer
    /// Sync to the account, and [`SyncError::Failed`] otherwise, including
    /// for invalid `project` or `repository` values, which are never sent.
    async fn sync_queue(
        &self,
        token: &AccessToken,
        project: &str,
        repository: Option<String>,
    ) -> Result<SyncQueue, SyncError>;

    /// Asks the platform's Sync whether `work` exists in the project it
    /// names, and takes the task for the session when no other session
    /// holds it.
    ///
    /// # Errors
    /// Returns [`SyncError::TaskInProgress`] when another session holds the
    /// work, [`SyncError::MilestoneRequired`] when no open milestone fits
    /// it, [`SyncError::ProjectUnavailable`] when the account has no such
    /// project, [`SyncError::SyncDisabled`] when the platform does not offer
    /// Sync to the account, and [`SyncError::Failed`] otherwise, including
    /// for `work` the contract does not allow, which is never sent.
    async fn start_sync_work(
        &self,
        token: &AccessToken,
        work: &SyncWork,
    ) -> Result<SyncStart, SyncError>;

    /// Reports that the session holding `task` with `claim_id` is active.
    ///
    /// # Errors
    /// Returns [`SyncError::ClaimLost`] or [`SyncError::TaskClosed`] when
    /// the session no longer holds the task, and the errors of
    /// [`Self::start_sync_work`].
    async fn report_sync_activity(
        &self,
        token: &AccessToken,
        task: &SyncTaskRef,
        claim_id: &ClaimId,
    ) -> Result<(), SyncError>;

    /// Finishes `task` with `summary` and an optional review request
    /// `result_url`, leaving its acceptance criteria unconfirmed: Agentty
    /// does not know whether anyone checked them. `work_follows_change` tells
    /// Sync that the user confirmed that the work follows what a person
    /// changed of an agent's decisions; it is sent only when set.
    ///
    /// # Errors
    /// Returns [`SyncError::DecisionChanged`] when a person changed a
    /// decision and `work_follows_change` is not set, and the errors of
    /// [`Self::report_sync_activity`].
    async fn finish_sync_task(
        &self,
        token: &AccessToken,
        task: &SyncTaskRef,
        claim_id: &ClaimId,
        summary: &str,
        result_url: Option<String>,
        work_follows_change: bool,
    ) -> Result<(), SyncError>;

    /// Adds or removes reference links on a held `task`, verified by
    /// `claim_id`.
    ///
    /// # Errors
    /// Returns the errors of [`Self::report_sync_activity`].
    async fn edit_sync_task_links(
        &self,
        token: &AccessToken,
        task: &SyncTaskRef,
        claim_id: &ClaimId,
        add: &[SyncTaskLink],
        remove: &[String],
    ) -> Result<(), SyncError>;

    /// Gives `task` up, as a session deleted or canceled before it is done
    /// does.
    ///
    /// # Errors
    /// Returns the errors of [`Self::report_sync_activity`].
    async fn release_sync_task(
        &self,
        token: &AccessToken,
        task: &SyncTaskRef,
        claim_id: &ClaimId,
    ) -> Result<(), SyncError>;

    /// Mints a short-lived Sync MCP token scoped to `project`.
    ///
    /// # Errors
    /// Returns [`SyncError::Failed`] when the project key is invalid, the
    /// platform returns an error, or the response omits a valid token or URL.
    async fn mint_sync_mcp_token(
        &self,
        token: &AccessToken,
        project: &str,
    ) -> Result<SyncMcpGrant, SyncError>;
}

/// Bearer token that signs this Agentty in to a platform. Its `Debug` form
/// hides the value.
#[derive(Clone, Eq, PartialEq)]
pub struct AccessToken(String);

impl AccessToken {
    /// Wraps a token the platform issued or that was stored earlier.
    pub fn new(token: String) -> Self {
        Self(token)
    }

    /// Returns the token for storage or an `Authorization` header.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("AccessToken(<redacted>)")
    }
}

/// Secret code that identifies one device sign-in while it is polled. Its
/// `Debug` form hides the value.
#[derive(Clone, Eq, PartialEq)]
pub struct DeviceCode(String);

impl DeviceCode {
    /// Wraps a device code the platform issued.
    pub fn new(device_code: String) -> Self {
        Self(device_code)
    }
}

impl fmt::Debug for DeviceCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DeviceCode(<redacted>)")
    }
}

/// One device sign-in the user approves in a browser.
#[derive(Clone, Eq, PartialEq)]
pub struct DeviceAuthorization {
    /// Code Agentty polls with.
    pub device_code: DeviceCode,
    /// Time after which the sign-in expires, at most an hour.
    pub expires_in: Duration,
    /// Shortest wait between polls, from one second to a minute.
    pub interval: Duration,
    /// Code the user confirms in the browser.
    pub user_code: String,
    /// Page where the user enters [`Self::user_code`].
    pub verification_uri: String,
    /// Page that carries the user code already, when the platform offers
    /// one.
    pub verification_uri_complete: Option<String>,
}

impl fmt::Debug for DeviceAuthorization {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DeviceAuthorization")
            .field("device_code", &self.device_code)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            // Either page may carry the user code in its query.
            .field("user_code", &"<redacted>")
            .field("verification_uri", &"<redacted>")
            .finish_non_exhaustive()
    }
}

/// Result of an approved device sign-in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignIn {
    /// Token for later requests.
    pub access_token: AccessToken,
    /// Login of the account that approved the sign-in.
    pub login: String,
}

/// The signed-in account and what the platform offers it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlatformAccount {
    /// Account login.
    pub login: String,
    /// Hosted remote control, when the platform offers a relay.
    pub remote_control: Option<RemoteControlService>,
    /// Whether the platform has Sync enabled for the account.
    pub sync: bool,
}

/// Proof that a session holds a Sync task. It goes only to the platform
/// that issued it, and its `Debug` form hides the value.
#[derive(Clone, Eq, PartialEq)]
pub struct ClaimId(String);

impl ClaimId {
    /// Wraps a claim the platform issued or that was stored earlier.
    pub fn new(claim_id: String) -> Self {
        Self(claim_id)
    }

    /// Returns the claim for storage or a request body.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ClaimId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ClaimId(<redacted>)")
    }
}

/// Short-lived project-scoped Sync MCP bearer token. Its `Debug` form hides
/// the value.
#[derive(Clone, Eq, PartialEq)]
pub struct SyncMcpToken(String);

impl SyncMcpToken {
    /// Wraps an `ags_` token issued by the platform.
    pub fn new(token: String) -> Self {
        Self(token)
    }

    /// Returns the token for an upstream `Authorization` header.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SyncMcpToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SyncMcpToken(<redacted>)")
    }
}

/// Minted Sync MCP endpoint grant returned by `POST
/// /api/v1/sync/projects/{project}/mcp-token`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncMcpGrant {
    /// Expiration timestamp in Unix milliseconds.
    pub expires_at_ms: u64,
    /// Validated Sync MCP Streamable HTTP endpoint URL (`https://` or loopback `http://`).
    pub mcp_url: String,
    /// Ephemeral `ags_` bearer token for `mcp_url`.
    pub token: SyncMcpToken,
}

/// Work a session's first message describes, as a start request sends it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncWork {
    /// The message, cut to 4,000 characters.
    pub brief: String,
    /// Task numbers the user declared to be other work.
    pub not_duplicates: Vec<u64>,
    /// Key of the Sync project the work goes to, which the user chose.
    pub project: String,
    /// The repository's `origin` remote as `host/path`.
    pub repository: String,
    /// Label of the session for the account's other sessions.
    pub session: String,
    /// Number of the open task or bug to claim directly.
    pub task_number: Option<u64>,
    /// Task the session takes over from the session holding it.
    pub takeover: Option<u64>,
    /// The message's first line that is not blank, cut to
    /// 200 characters.
    pub title: String,
}

impl SyncWork {
    /// Returns whether every field fits the platform contract; anything
    /// else is never sent.
    fn is_valid(&self) -> bool {
        let base_valid = is_sync_project(&self.project)
            && platform_sync::is_sync_repository(&self.repository)
            && self.brief.chars().count() <= platform_sync::MAX_BRIEF_CHARS
            && (1..=platform_sync::MAX_SESSION_CHARS).contains(&self.session.chars().count());
        if !base_valid {
            return false;
        }
        if let Some(task_number) = self.task_number {
            return task_number > 0
                && self.takeover.is_none()
                && self.not_duplicates.is_empty()
                && self.title.chars().count() <= platform_sync::MAX_TITLE_CHARS;
        }

        (1..=platform_sync::MAX_TITLE_CHARS).contains(&self.title.chars().count())
    }
}

/// A project's work queue grouped by readiness, filtered optionally by
/// repository.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SyncQueue {
    /// Open unclaimed or held tasks that carry an explicit block or broken
    /// dependencies, ordered by rank.
    pub blocked: Vec<SyncQueueBlockedItem>,
    /// Held tasks currently in progress.
    pub in_progress: Vec<SyncQueueInProgressItem>,
    /// Blocked entries left out once the response budget was reached.
    pub more_blocked: u64,
    /// In-progress entries left out once the response budget was reached.
    pub more_in_progress: u64,
    /// Owner-queue entries left out once the response budget was reached.
    pub more_owner_queue: u64,
    /// Ready entries left out once the response budget was reached.
    pub more_ready: u64,
    /// Tasks waiting on a person's input in Sync's rank order.
    pub owner_queue: Vec<SyncQueueOwnerItem>,
    /// Key of the Sync project.
    pub project: String,
    /// Unclaimed tasks and bugs ready to start, ordered by milestone rank
    /// and number.
    pub ready: Vec<SyncQueueReadyItem>,
}

/// Milestone reference attached to a Sync queue item.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncQueueMilestone {
    /// Milestone number within its project.
    pub number: u64,
    /// Milestone title fit for the terminal.
    pub title: String,
}

/// Pre-start or mid-work required human-input gate attached to a ready task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncHumanInputGate {
    /// Short summary of what input the owner must provide.
    pub what: String,
    /// Gate timing (`before_start` or `mid_work`).
    pub when: String,
}

/// One ready unclaimed task on a project's Sync queue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncQueueReadyItem {
    /// Pending required gate when one applies to this task.
    pub human_input_required: Option<SyncHumanInputGate>,
    /// Task kind (`task` or `bug`).
    pub kind: String,
    /// Milestone the task belongs to.
    pub milestone: SyncQueueMilestone,
    /// Task number within its project.
    pub number: u64,
    /// Repository the task names, when set.
    pub repository: Option<String>,
    /// Task title fit for the terminal.
    pub title: String,
    /// Task web page URL on this platform, when valid.
    pub url: Option<String>,
}

/// One held task currently in progress on a project's Sync queue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncQueueInProgressItem {
    /// Holder session metadata.
    pub holder: SyncHolder,
    /// Milestone the task belongs to.
    pub milestone: SyncQueueMilestone,
    /// Task number within its project.
    pub number: u64,
    /// Repository the task names, when set.
    pub repository: Option<String>,
    /// Whether Sync considers the claim stale.
    pub stale: bool,
    /// Task title fit for the terminal.
    pub title: String,
    /// Task web page URL on this platform, when valid.
    pub url: Option<String>,
}

/// One blocked task on a project's Sync queue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncQueueBlockedItem {
    /// Canceled prerequisite task numbers breaking this task.
    pub broken: Vec<u64>,
    /// Milestone the task belongs to.
    pub milestone: SyncQueueMilestone,
    /// Task number within its project.
    pub number: u64,
    /// Explicit block reason, when set.
    pub reason: Option<String>,
    /// Repository the task names, when set.
    pub repository: Option<String>,
    /// Task title fit for the terminal.
    pub title: String,
    /// Task web page URL on this platform, when valid.
    pub url: Option<String>,
}

/// One owner-queue item on a project's Sync queue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncQueueOwnerItem {
    /// Open tasks blocked downstream by this task, when known.
    pub holds_up: Option<u64>,
    /// Forecast human-input level.
    pub level: String,
    /// Milestone the task belongs to.
    pub milestone: SyncQueueMilestone,
    /// Task number within its project.
    pub number: u64,
    /// Repository the task names, when set.
    pub repository: Option<String>,
    /// Task title fit for the terminal.
    pub title: String,
    /// Task web page URL on this platform, when valid.
    pub url: Option<String>,
    /// Prompt or question for the owner, when set.
    pub what: Option<String>,
    /// When the input is needed (`before_start`, `mid_work`, `at_landing`).
    pub when: Option<String>,
}

/// The Sync projects an account can choose from.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SyncProjects {
    /// How many projects the answer left out because they did not fit.
    pub more_projects: u64,
    /// Projects in key order.
    pub projects: Vec<SyncProject>,
}

/// A Sync project an account can choose.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncProject {
    /// Key that names the project in every Sync request.
    pub key: String,
    /// Name of the project, fit for the terminal.
    pub name: String,
    /// Repository the project is for, fit for the terminal, when it names
    /// one.
    pub repository: Option<String>,
}

/// A Sync task, as an answer names it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncTask {
    /// Full bounded Sync context for the task, when provided by the platform.
    pub context: Option<TaskContext>,
    /// Milestone the task belongs to, when the answer named one within the
    /// contract: its title fit for the terminal, its goal as sent.
    pub milestone: Option<TaskMilestone>,
    /// Task number within its project.
    pub number: u64,
    /// Project of the task, safe in a request path.
    pub project: String,
    /// Task title, fit for the terminal.
    pub title: String,
    /// Task page, kept only when it is one of the platform's own pages.
    pub url: Option<String>,
}

impl SyncTask {
    /// Returns the reference later requests about the task use.
    pub fn reference(&self) -> SyncTaskRef {
        SyncTaskRef {
            number: self.number,
            project: self.project.clone(),
        }
    }
}

/// The project and number later requests about a task name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncTaskRef {
    /// Task number within its project.
    pub number: u64,
    /// Project of the task.
    pub project: String,
}

/// One link attached to or added to a Sync task.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SyncTaskLink {
    /// Optional short human-readable label (for example `"branch"` or
    /// `"pr"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Link target (a branch name or `http://`/`https://` URL).
    pub target: String,
}

impl SyncTaskLink {
    /// Returns a `"branch"` link targeting `branch_name`.
    pub fn branch(branch_name: impl Into<String>) -> Self {
        Self {
            label: Some("branch".to_string()),
            target: branch_name.into(),
        }
    }

    /// Returns a `"pr"` link targeting the review request web URL `url`.
    pub fn pull_request(url: impl Into<String>) -> Self {
        Self {
            label: Some("pr".to_string()),
            target: url.into(),
        }
    }
}

/// Answer to a start request: the task the session now holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncStart {
    /// Proof that the session holds the task.
    pub claim_id: ClaimId,
    /// Whether the platform created the task, rather than handing the
    /// session an open task that said the same thing.
    pub created: bool,
    /// The repository's other work that sessions hold, latest activity
    /// first, at most 20 tasks.
    pub in_progress: Vec<SyncWorkInProgress>,
    /// Task the session holds.
    pub task: SyncTask,
}

/// Another session's task in progress in the same repository.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncWorkInProgress {
    /// Last activity of the holding session, in milliseconds since the
    /// Unix epoch.
    pub last_activity_at_ms: u64,
    /// Task number within its project.
    pub number: u64,
    /// Label of the holding session, fit for the terminal, when the
    /// holding client gave one.
    pub session: Option<String>,
    /// Task title, fit for the terminal.
    pub title: String,
}

/// The session that holds work another session asked to start.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncHolder {
    /// Last activity of the holding session, in milliseconds since the
    /// Unix epoch.
    pub last_activity_at_ms: u64,
    /// Label of the holding session, fit for the terminal, when the
    /// holding client gave one.
    pub session: Option<String>,
}

/// Why a Sync request did not succeed.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SyncError {
    /// Another session holds the work.
    #[error("Another session holds task #{}.", task.number)]
    TaskInProgress {
        /// The session holding it.
        holder: SyncHolder,
        /// The task it holds, boxed to keep the error small.
        task: Box<SyncTask>,
    },
    /// The session's claim no longer holds the task: another session took the
    /// task over, or the claim was released.
    #[error("This session no longer holds the task.")]
    ClaimLost,
    /// The task was finished or canceled elsewhere.
    #[error("The task was finished or canceled elsewhere.")]
    TaskClosed,
    /// The account has no Sync project with the key the work names.
    #[error("{}", project_unavailable_text(message.as_deref()))]
    ProjectUnavailable {
        /// The platform's explanation, fit for the terminal, when it sent
        /// one.
        message: Option<String>,
    },
    /// The platform does not have Sync enabled for the account.
    #[error("The platform does not offer Sync to this account.")]
    SyncDisabled,
    /// No open milestone fits the work, so the session gets no task.
    #[error("{}", milestone_required_text(message.as_deref()))]
    MilestoneRequired {
        /// The platform's suggestion, fit for the terminal, when it sent
        /// one.
        message: Option<String>,
    },
    /// The task needs a person's input before a session can claim or finish it.
    #[error("{}", human_input_required_text(message.as_deref(), task))]
    HumanInputRequired {
        /// The platform's question or explanation, fit for the terminal, when
        /// sent.
        message: Option<String>,
        /// The gated task named in the refusal.
        task: Box<SyncTask>,
    },
    /// A person changed what an agent decided on the task, so it is finished
    /// only once the user confirms that the work follows the change.
    #[error("A person changed what an agent decided on task #{}.", task.number)]
    DecisionChanged {
        /// The changed decisions, at least one.
        answers: Vec<ChangedAnswer>,
        /// The task, boxed to keep the error small.
        task: Box<SyncTask>,
    },
    /// Any other failure, a timeout included.
    #[error("{0}")]
    Failed(PlatformError),
}

/// A person's answer that replaced what an agent decided, each text fit for
/// the terminal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangedAnswer {
    /// The person's latest answer, which the work has to follow.
    pub answer: String,
    /// The question it answers.
    pub question: String,
}

impl SyncError {
    /// Returns why Sync refused a takeover that this error answered, or
    /// `None` when the error is no such refusal. A refusal gives this
    /// session no claim; the task's holder may have released it meanwhile.
    pub fn takeover_refusal(&self) -> Option<String> {
        match self {
            Self::TaskInProgress { .. } | Self::HumanInputRequired { .. } => Some(self.to_string()),
            Self::Failed(PlatformError::Rejected { message, status })
                if *status == StatusCode::UNPROCESSABLE_ENTITY.as_u16() =>
            {
                Some(message.clone().unwrap_or_else(|| self.to_string()))
            }
            _ => None,
        }
    }
}

/// Hosted remote control that a platform offers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteControlService {
    /// Page a pairing link opens, in place of the relay's own page.
    pub pairing_url: String,
    /// Relay registered instances connect to, such as
    /// `wss://relay.example`.
    pub relay_url: String,
}

/// An instance as the platform registered it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisteredInstance {
    /// Identifier the relay routes by.
    pub instance_id: String,
    /// Name the platform shows for the instance.
    pub name: String,
}

/// Why a platform request did not succeed.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PlatformError {
    /// The user has not approved or denied the sign-in yet.
    #[error("The sign-in is waiting for approval.")]
    AuthorizationPending,
    /// The user denied the sign-in.
    #[error("The sign-in was denied.")]
    AccessDenied,
    /// The sign-in expired before the user approved it.
    #[error("The sign-in code expired.")]
    ExpiredToken,
    /// The account holds as many instances as the platform allows.
    #[error("This account has as many instances registered as the platform allows.")]
    InstanceLimit,
    /// The instance identifier is not a hexadecimal SHA-256 digest, so no
    /// request was sent.
    #[error("This Agentty's instance identifier is malformed.")]
    InvalidInstance,
    /// A value of the request does not fit the platform contract, so no
    /// request was sent.
    #[error("The request does not fit what the platform accepts, so it was not sent.")]
    InvalidRequest,
    /// The answer was not what the platform contract describes.
    #[error("The platform sent an answer Agentty does not understand.")]
    InvalidResponse,
    /// The token was revoked or never existed.
    #[error("The platform no longer accepts this sign-in.")]
    InvalidToken,
    /// The platform refused the request with another error.
    #[error("The platform refused the request ({status}){}", message_suffix(message.as_deref()))]
    Rejected {
        /// Safe text the platform sent, when any.
        message: Option<String>,
        /// HTTP status code.
        status: u16,
    },
    /// The platform asks for fewer requests.
    #[error("The platform asks Agentty to wait before trying again.")]
    RateLimited {
        /// Wait the platform asked for, when it named one.
        retry_after: Option<Duration>,
    },
    /// The user has not decided yet and Agentty should poll less often.
    #[error("The platform asks Agentty to poll less often.")]
    SlowDown,
    /// The platform could not be reached or did not answer in time.
    #[error("Could not reach the platform.")]
    Unreachable,
    /// The account is on the platform's waitlist and has no access yet.
    #[error("This account is on the platform's waitlist and has no access yet.")]
    Waitlisted,
}

/// Returns the text of [`SyncError::MilestoneRequired`]: the platform's
/// `message`, or a plain statement when it sent none.
fn milestone_required_text(message: Option<&str>) -> &str {
    message.unwrap_or(
        "No open milestone of the platform's Sync fits this work. Create one for the new \
         initiative, then start again.",
    )
}

/// Returns the text of [`SyncError::HumanInputRequired`]: the platform's
/// `message`, or a plain statement naming the gated task when none was sent.
fn human_input_required_text(message: Option<&str>, task: &SyncTask) -> String {
    message.map_or_else(
        || format!("Task #{} requires a person's input first.", task.number),
        str::to_string,
    )
}

/// Returns the text of [`SyncError::ProjectUnavailable`]: the platform's
/// `message`, or a plain statement when it sent none.
fn project_unavailable_text(message: Option<&str>) -> &str {
    message.unwrap_or("The account has no Sync project with the chosen key.")
}

/// Formats a platform message after the status in
/// [`PlatformError::Rejected`].
fn message_suffix(message: Option<&str>) -> String {
    message.map_or_else(|| ".".to_string(), |message| format!(": {message}"))
}

/// [`PlatformClient`] over HTTPS.
pub struct HttpPlatformClient {
    base_url: String,
    http: Client,
}

impl HttpPlatformClient {
    /// Builds a client for the platform at `base_url`, which
    /// [`crate::domain::remote_url::parse_platform_url`] accepted.
    ///
    /// # Errors
    /// Returns [`PlatformError::Unreachable`] when no HTTP client can be
    /// built.
    pub fn new(base_url: &str) -> Result<Self, PlatformError> {
        // Idempotent: TLS connections need a process-wide provider.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let builder = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent(concat!("agentty/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none());
        let http = builder.build().map_err(|_| PlatformError::Unreachable)?;

        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            http,
        })
    }

    /// Starts a request to `path` on the platform.
    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base_url))
    }

    /// Starts a request to `path` that presents `token`.
    fn authorized(&self, method: Method, path: &str, token: &AccessToken) -> RequestBuilder {
        // Marks the header sensitive, so it never shows in `Debug` output.
        self.request(method, path).bearer_auth(token.expose())
    }

    /// Sends `request` and decodes a successful JSON answer.
    async fn fetch<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
    ) -> Result<T, PlatformError> {
        let body = send(request).await?;

        serde_json::from_slice(&body).map_err(|_| PlatformError::InvalidResponse)
    }

    /// Sends a Sync `request` and returns the body of a successful answer,
    /// or the Sync error an unsuccessful one describes.
    async fn send_sync(&self, request: RequestBuilder) -> Result<Vec<u8>, SyncError> {
        let (status, retry_after, body) = send_raw(request).await.map_err(SyncError::Failed)?;
        if status.is_success() {
            return Ok(body);
        }

        Err(sync_error_for(status, &body, retry_after, &self.base_url))
    }
}

#[async_trait]
impl PlatformClient for HttpPlatformClient {
    async fn start_device_authorization(
        &self,
        client_name: &str,
    ) -> Result<DeviceAuthorization, PlatformError> {
        let request = self
            .request(Method::POST, "/api/v1/device/authorizations")
            .json(&serde_json::json!({ "client_name": client_name }));
        let answer: DeviceAuthorizationBody = self.fetch(request).await?;

        answer.validate()
    }

    async fn poll_device_token(&self, device_code: &DeviceCode) -> Result<SignIn, PlatformError> {
        let request = self
            .request(Method::POST, "/api/v1/device/token")
            .json(&serde_json::json!({ "device_code": device_code.0 }));
        let answer: DeviceTokenBody = self.fetch(request).await?;
        if answer.access_token.is_empty() {
            return Err(PlatformError::InvalidResponse);
        }

        Ok(SignIn {
            access_token: AccessToken::new(answer.access_token),
            login: answer.account.validated_login()?,
        })
    }

    async fn account(&self, token: &AccessToken) -> Result<PlatformAccount, PlatformError> {
        let request = self.authorized(Method::GET, "/api/v1/account", token);
        let answer: AccountBody = self.fetch(request).await?;
        let remote_control = answer
            .services
            .remote_control
            .map(|service| {
                Ok(RemoteControlService {
                    pairing_url: parse_page_url(&service.pairing_url)
                        .map_err(|_| PlatformError::InvalidResponse)?,
                    relay_url: parse_relay_url(&service.relay_url)
                        .map_err(|_| PlatformError::InvalidResponse)?,
                })
            })
            .transpose()?;

        Ok(PlatformAccount {
            login: answer.account.validated_login()?,
            remote_control,
            sync: matches!(answer.services.sync, Some(serde_json::Value::Object(_))),
        })
    }

    async fn register_instance(
        &self,
        token: &AccessToken,
        instance_id: &str,
        name: &str,
    ) -> Result<RegisteredInstance, PlatformError> {
        let request = self
            .authorized(Method::PUT, &instance_path(instance_id)?, token)
            .json(&serde_json::json!({ "name": name }));
        let answer: InstanceBody = self.fetch(request).await?;
        let name =
            display_text(&answer.name, MAX_TEXT_CHARS).ok_or(PlatformError::InvalidResponse)?;
        if answer.instance_id != instance_id {
            return Err(PlatformError::InvalidResponse);
        }

        Ok(RegisteredInstance {
            instance_id: answer.instance_id,
            name,
        })
    }

    async fn remove_instance(
        &self,
        token: &AccessToken,
        instance_id: &str,
    ) -> Result<(), PlatformError> {
        let request = self.authorized(Method::DELETE, &instance_path(instance_id)?, token);
        let (status, retry_after, body) = send_raw(request).await?;
        // A platform that has no such registration, or no such route, has
        // nothing to remove.
        if status.is_success() || status == StatusCode::NOT_FOUND {
            return Ok(());
        }

        Err(error_for(status, &body, retry_after))
    }

    async fn revoke_token(&self, token: &AccessToken) -> Result<(), PlatformError> {
        send(self.authorized(Method::DELETE, "/api/v1/token", token)).await?;

        Ok(())
    }

    async fn list_sync_projects(&self, token: &AccessToken) -> Result<SyncProjects, SyncError> {
        let request = self.authorized(Method::GET, "/api/v1/sync/projects", token);
        let body = self.send_sync(request).await?;
        let answer: SyncProjectsBody =
            serde_json::from_slice(&body).map_err(|_| invalid_sync_response())?;

        Ok(answer.validate())
    }

    async fn sync_queue(
        &self,
        token: &AccessToken,
        project: &str,
        repository: Option<String>,
    ) -> Result<SyncQueue, SyncError> {
        if !is_sync_project(project)
            || repository
                .as_deref()
                .is_some_and(|repo| !platform_sync::is_sync_repository(repo))
        {
            return Err(SyncError::Failed(PlatformError::InvalidRequest));
        }
        let path = match repository.as_deref() {
            Some(repo) => format!(
                "/api/v1/sync/projects/{project}/queue?repository={}",
                encode_repo_query(repo)
            ),
            None => format!("/api/v1/sync/projects/{project}/queue"),
        };
        let request = self.authorized(Method::GET, &path, token);
        let body = self.send_sync(request).await?;
        let answer: SyncQueueBody =
            serde_json::from_slice(&body).map_err(|_| invalid_sync_response())?;

        answer.validate(&self.base_url)
    }

    async fn start_sync_work(
        &self,
        token: &AccessToken,
        work: &SyncWork,
    ) -> Result<SyncStart, SyncError> {
        if !work.is_valid() {
            return Err(SyncError::Failed(PlatformError::InvalidRequest));
        }
        let mut body = serde_json::Map::from_iter([
            ("project".to_string(), serde_json::json!(work.project)),
            ("repository".to_string(), serde_json::json!(work.repository)),
            ("session".to_string(), serde_json::json!(work.session)),
        ]);
        if let Some(task_number) = work.task_number {
            body.insert("task_number".to_string(), serde_json::json!(task_number));
            if !work.title.is_empty() {
                body.insert("title".to_string(), serde_json::json!(work.title));
            }
            if !work.brief.is_empty() {
                body.insert("brief".to_string(), serde_json::json!(work.brief));
            }
        } else {
            body.insert("brief".to_string(), serde_json::json!(work.brief));
            body.insert("title".to_string(), serde_json::json!(work.title));
            if let Some(takeover) = work.takeover {
                body.insert("takeover".to_string(), serde_json::json!(takeover));
            }
            if !work.not_duplicates.is_empty() {
                body.insert(
                    "not_duplicates".to_string(),
                    serde_json::json!(work.not_duplicates),
                );
            }
        }
        let request = self
            .authorized(Method::POST, "/api/v1/sync/work", token)
            .json(&serde_json::Value::Object(body));
        let body = self.send_sync(request).await?;
        let answer: SyncStartBody =
            serde_json::from_slice(&body).map_err(|_| invalid_sync_response())?;

        answer.validate(&self.base_url)
    }

    async fn report_sync_activity(
        &self,
        token: &AccessToken,
        task: &SyncTaskRef,
        claim_id: &ClaimId,
    ) -> Result<(), SyncError> {
        let request = self
            .authorized(Method::POST, &sync_task_path(task, "activity")?, token)
            .json(&serde_json::json!({ "claim_id": claim_id.expose() }));
        self.send_sync(request).await?;

        Ok(())
    }

    async fn finish_sync_task(
        &self,
        token: &AccessToken,
        task: &SyncTaskRef,
        claim_id: &ClaimId,
        summary: &str,
        result_url: Option<String>,
        work_follows_change: bool,
    ) -> Result<(), SyncError> {
        let summary_chars = summary.chars().count();
        if !(1..=platform_sync::MAX_SUMMARY_CHARS).contains(&summary_chars) {
            return Err(SyncError::Failed(PlatformError::InvalidRequest));
        }
        let mut body = serde_json::json!({ "claim_id": claim_id.expose(), "summary": summary });
        if let Some(result_url) = result_url {
            body["result_url"] = serde_json::json!(result_url);
        }
        if work_follows_change {
            body["work_follows_change"] = serde_json::json!(true);
        }
        let request = self
            .authorized(Method::POST, &sync_task_path(task, "finish")?, token)
            .json(&body);
        self.send_sync(request).await?;

        Ok(())
    }

    async fn edit_sync_task_links(
        &self,
        token: &AccessToken,
        task: &SyncTaskRef,
        claim_id: &ClaimId,
        add: &[SyncTaskLink],
        remove: &[String],
    ) -> Result<(), SyncError> {
        if add.is_empty() && remove.is_empty() {
            return Ok(());
        }
        if add.len() > TaskContext::MAX_LINKS
            || remove.len() > TaskContext::MAX_LINKS
            || add.iter().any(|link| link.target.trim().is_empty())
            || remove.iter().any(|target| target.trim().is_empty())
        {
            return Err(SyncError::Failed(PlatformError::InvalidRequest));
        }
        let mut body = serde_json::Map::new();
        body.insert("claim_id".to_string(), serde_json::json!(claim_id.expose()));
        if !add.is_empty() {
            body.insert("add".to_string(), serde_json::json!(add));
        }
        if !remove.is_empty() {
            body.insert("remove".to_string(), serde_json::json!(remove));
        }
        let request = self
            .authorized(Method::POST, &sync_task_path(task, "links")?, token)
            .json(&serde_json::Value::Object(body));
        self.send_sync(request).await?;

        Ok(())
    }

    async fn release_sync_task(
        &self,
        token: &AccessToken,
        task: &SyncTaskRef,
        claim_id: &ClaimId,
    ) -> Result<(), SyncError> {
        let request = self
            .authorized(Method::POST, &sync_task_path(task, "release")?, token)
            .json(&serde_json::json!({ "claim_id": claim_id.expose() }));
        self.send_sync(request).await?;

        Ok(())
    }

    async fn mint_sync_mcp_token(
        &self,
        token: &AccessToken,
        project: &str,
    ) -> Result<SyncMcpGrant, SyncError> {
        if !is_sync_project(project) {
            return Err(SyncError::Failed(PlatformError::InvalidRequest));
        }
        let request = self.authorized(
            Method::POST,
            &format!("/api/v1/sync/projects/{project}/mcp-token"),
            token,
        );
        let body = self.send_sync(request).await?;
        let answer: SyncMcpGrantBody =
            serde_json::from_slice(&body).map_err(|_| invalid_sync_response())?;

        answer.validate()
    }
}

/// Percent-encodes the `:` and `/` delimiters inside a validated repository
/// path for the `repository` query parameter.
fn encode_repo_query(repository: &str) -> String {
    let mut encoded = String::with_capacity(repository.len());
    for byte in repository.bytes() {
        match byte {
            b'/' => encoded.push_str("%2F"),
            b':' => encoded.push_str("%3A"),
            _ => encoded.push(char::from(byte)),
        }
    }

    encoded
}

/// Returns the API path of `route` for `task`. A project an answer named
/// could change the path a token is sent to unless it is a plain name, so
/// anything else is refused before any request.
fn sync_task_path(task: &SyncTaskRef, route: &str) -> Result<String, SyncError> {
    if !is_sync_project(&task.project) {
        return Err(SyncError::Failed(PlatformError::InvalidRequest));
    }

    Ok(format!(
        "/api/v1/sync/projects/{}/tasks/{}/{route}",
        task.project, task.number
    ))
}

/// Returns whether `project` is a name safe in a request path.
fn is_sync_project(project: &str) -> bool {
    !project.is_empty()
        && project.chars().count() <= MAX_SYNC_PROJECT_CHARS
        && !matches!(project, "." | "..")
        && project
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._~-".contains(&byte))
}

/// Returns the error for a Sync answer Agentty does not understand.
fn invalid_sync_response() -> SyncError {
    SyncError::Failed(PlatformError::InvalidResponse)
}

/// Maps an unsuccessful Sync answer to the error its status and `error`
/// code describe; a conflict that does not name its task and holder is
/// one Agentty does not understand.
fn sync_error_for(
    status: StatusCode,
    body: &[u8],
    retry_after: Option<Duration>,
    base_url: &str,
) -> SyncError {
    let answer: SyncErrorBody = serde_json::from_slice(body).unwrap_or_default();
    match (status, answer.error.as_str()) {
        (StatusCode::CONFLICT, "task_in_progress") => {
            let (Some(task), Some(holder)) = (answer.task, answer.holder) else {
                return invalid_sync_response();
            };
            let Ok(task) = task.validate(base_url) else {
                return invalid_sync_response();
            };

            SyncError::TaskInProgress {
                holder: SyncHolder {
                    last_activity_at_ms: holder.last_activity_at_ms,
                    session: session_label_text(holder.session.as_deref()),
                },
                task: Box::new(task),
            }
        }
        (StatusCode::CONFLICT, "claim_lost") => SyncError::ClaimLost,
        (StatusCode::CONFLICT, "task_closed") => SyncError::TaskClosed,
        (StatusCode::CONFLICT, "human_input_required") => {
            let Some(task) = answer.task else {
                return invalid_sync_response();
            };
            let Ok(task) = task.validate(base_url) else {
                return invalid_sync_response();
            };

            SyncError::HumanInputRequired {
                message: answer.message.as_deref().and_then(sync_message_text),
                task: Box::new(task),
            }
        }
        (StatusCode::CONFLICT, "decision_changed") => {
            decision_changed_error(&answer.answers, answer.task, base_url)
        }
        (StatusCode::CONFLICT, "milestone_required") => SyncError::MilestoneRequired {
            message: answer.message.as_deref().and_then(sync_message_text),
        },
        (StatusCode::NOT_FOUND, "project_unavailable") => SyncError::ProjectUnavailable {
            message: answer.message.as_deref().and_then(sync_message_text),
        },
        (StatusCode::FORBIDDEN, "sync_disabled") => SyncError::SyncDisabled,
        _ => SyncError::Failed(match error_for(status, body, retry_after) {
            PlatformError::Rejected { status, .. } => PlatformError::Rejected {
                message: answer.message.as_deref().and_then(sync_message_text),
                status,
            },
            error => error,
        }),
    }
}

/// Returns the error of a finish refused because a person gave `answers` in
/// place of an agent's decisions on `task`. An answer that cannot be shown
/// makes the whole refusal one Agentty does not understand, since the user
/// would otherwise confirm what the session never showed.
fn decision_changed_error(
    answers: &[ChangedAnswerField],
    task: Option<SyncTaskField>,
    base_url: &str,
) -> SyncError {
    let answers: Option<Vec<ChangedAnswer>> = answers
        .iter()
        .map(|changed| {
            Some(ChangedAnswer {
                answer: one_line_text(&changed.answer, MAX_SYNC_ANSWER_CHARS)?,
                question: sync_message_text(&changed.question)?,
            })
        })
        .collect();
    let task = task.and_then(|task| task.validate(base_url).ok());

    match (answers, task) {
        (Some(answers), Some(task)) if !answers.is_empty() => SyncError::DecisionChanged {
            answers,
            task: Box::new(task),
        },
        _ => invalid_sync_response(),
    }
}

/// Returns a Sync message from an answer fit for the terminal: one line,
/// with no hidden characters, cut to [`MAX_SYNC_MESSAGE_CHARS`], or
/// `None` when nothing printable is left.
fn sync_message_text(message: &str) -> Option<String> {
    one_line_text(message, MAX_SYNC_MESSAGE_CHARS)
}

/// Returns `message` as one line without hidden characters, cut to
/// `max_chars`, or `None` when nothing printable is left.
fn one_line_text(message: &str, max_chars: usize) -> Option<String> {
    let visible: String = message
        .chars()
        .filter(|character| character.is_whitespace() || !is_hidden_character(*character))
        .collect();
    let one_line = visible.split_whitespace().collect::<Vec<_>>().join(" ");

    display_text(&one_line, max_chars)
}

/// Returns a session label from an answer fit for the terminal, or `None`
/// for a missing label or one with nothing printable.
fn session_label_text(session: Option<&str>) -> Option<String> {
    session.and_then(|session| display_text(session, platform_sync::MAX_SESSION_CHARS))
}

/// Returns the API path of the instance `instance_id`, the hexadecimal
/// fingerprint of its relay key. Anything else could change the path a
/// token is sent to, so it is refused before any request.
fn instance_path(instance_id: &str) -> Result<String, PlatformError> {
    let is_fingerprint = instance_id.len() == INSTANCE_ID_CHARS
        && instance_id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if !is_fingerprint {
        return Err(PlatformError::InvalidInstance);
    }

    Ok(format!("/api/v1/instances/{instance_id}"))
}

/// Sends `request` and returns the body of a successful answer, or the
/// error an unsuccessful one describes.
async fn send(request: RequestBuilder) -> Result<Vec<u8>, PlatformError> {
    let (status, retry_after, body) = send_raw(request).await?;
    if status.is_success() {
        return Ok(body);
    }

    Err(error_for(status, &body, retry_after))
}

/// Sends `request` and returns the status, the wait a `Retry-After` asks
/// for, and the body of any answer; fails only when no answer arrives or
/// it is too large.
async fn send_raw(
    request: RequestBuilder,
) -> Result<(StatusCode, Option<Duration>, Vec<u8>), PlatformError> {
    let response = request
        .send()
        .await
        .map_err(|_| PlatformError::Unreachable)?;
    let status = response.status();
    let retry_after = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    let body = read_body(response).await?;

    Ok((status, retry_after, body))
}

/// Reads at most [`MAX_RESPONSE_BYTES`] of `response`, failing on a larger
/// body.
async fn read_body(mut response: Response) -> Result<Vec<u8>, PlatformError> {
    let mut body = Vec::new();
    loop {
        let next = response.chunk().await;
        let Some(chunk) = next.map_err(|_| PlatformError::Unreachable)? else {
            break;
        };
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(PlatformError::InvalidResponse);
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

/// Maps an unsuccessful answer to the error its status and `error` code
/// describe.
fn error_for(status: StatusCode, body: &[u8], retry_after: Option<Duration>) -> PlatformError {
    let answer: ErrorBody = serde_json::from_slice(body).unwrap_or_default();
    match (status, answer.error.as_str()) {
        (StatusCode::UNAUTHORIZED, _) => PlatformError::InvalidToken,
        (StatusCode::TOO_MANY_REQUESTS, _) => PlatformError::RateLimited { retry_after },
        (StatusCode::FORBIDDEN, "waitlisted") => PlatformError::Waitlisted,
        (StatusCode::FORBIDDEN, "instance_limit") => PlatformError::InstanceLimit,
        (StatusCode::BAD_REQUEST, "authorization_pending") => PlatformError::AuthorizationPending,
        (StatusCode::BAD_REQUEST, "slow_down") => PlatformError::SlowDown,
        (StatusCode::BAD_REQUEST, "access_denied") => PlatformError::AccessDenied,
        (StatusCode::BAD_REQUEST, "expired_token") => PlatformError::ExpiredToken,
        _ => PlatformError::Rejected {
            message: answer
                .message
                .as_deref()
                .and_then(|message| display_text(message, MAX_TEXT_CHARS)),
            status: status.as_u16(),
        },
    }
}

/// Returns `text` without control characters or outer whitespace, cut to
/// `max_chars`, or `None` when nothing printable is left.
fn display_text(text: &str, max_chars: usize) -> Option<String> {
    let text: String = text
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let text: String = text.trim().chars().take(max_chars).collect();
    let text = text.trim_end();

    (!text.is_empty()).then(|| text.to_string())
}

/// Body of an error answer.
#[derive(Default, Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: String,
    #[serde(default)]
    message: Option<String>,
}

/// Body of `POST /api/v1/device/authorizations`.
#[derive(Deserialize)]
struct DeviceAuthorizationBody {
    device_code: String,
    expires_in: u64,
    #[serde(default)]
    interval: Option<u64>,
    user_code: String,
    verification_uri: String,
    #[serde(default)]
    verification_uri_complete: Option<String>,
}

impl DeviceAuthorizationBody {
    /// Checks every field the terminal shows or the browser opens.
    fn validate(self) -> Result<DeviceAuthorization, PlatformError> {
        let is_user_code = !self.user_code.is_empty()
            && self.user_code.chars().count() <= MAX_USER_CODE_CHARS
            && self
                .user_code
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '-');
        if !is_user_code || self.device_code.is_empty() || self.expires_in == 0 {
            return Err(PlatformError::InvalidResponse);
        }
        let page = |url: &str| parse_page_url(url).map_err(|_| PlatformError::InvalidResponse);
        let verification_uri = page(&self.verification_uri)?;
        let verification_uri_complete = self
            .verification_uri_complete
            .as_deref()
            .map(page)
            .transpose()?;
        let interval = self
            .interval
            .map_or(DEFAULT_POLL_INTERVAL, Duration::from_secs)
            .clamp(MIN_POLL_INTERVAL, MAX_POLL_INTERVAL);

        Ok(DeviceAuthorization {
            device_code: DeviceCode::new(self.device_code),
            expires_in: Duration::from_secs(self.expires_in).min(MAX_EXPIRES_IN),
            interval,
            user_code: self.user_code,
            verification_uri,
            verification_uri_complete,
        })
    }
}

/// Body of a successful `POST /api/v1/device/token`.
#[derive(Deserialize)]
struct DeviceTokenBody {
    access_token: String,
    account: AccountField,
}

/// The `account` object of several answers.
#[derive(Deserialize)]
struct AccountField {
    login: String,
}

impl AccountField {
    /// Returns the login fit for the terminal.
    fn validated_login(&self) -> Result<String, PlatformError> {
        display_text(&self.login, MAX_TEXT_CHARS).ok_or(PlatformError::InvalidResponse)
    }
}

/// Body of `GET /api/v1/account`.
#[derive(Deserialize)]
struct AccountBody {
    account: AccountField,
    #[serde(default)]
    services: ServicesField,
}

/// The `services` object of the account answer.
#[derive(Default, Deserialize)]
struct ServicesField {
    #[serde(default)]
    remote_control: Option<RemoteControlField>,
    /// Present, as an object Agentty reads nothing from, while the
    /// platform has Sync enabled for the account.
    #[serde(default)]
    sync: Option<serde_json::Value>,
}

/// The `services.remote_control` object of the account answer.
#[derive(Deserialize)]
struct RemoteControlField {
    pairing_url: String,
    relay_url: String,
}

/// Body of `PUT /api/v1/instances/{instance_id}`.
#[derive(Deserialize)]
struct InstanceBody {
    instance_id: String,
    name: String,
}

/// Body of `GET /api/v1/sync/projects`.
#[derive(Deserialize)]
struct SyncProjectsBody {
    more_projects: u64,
    /// Read entry by entry, so one project Agentty cannot read does not
    /// hide the others.
    projects: Vec<serde_json::Value>,
}

impl SyncProjectsBody {
    /// Keeps the projects whose key is safe in a request path and whose
    /// text the terminal can show, and counts the entries it drops among
    /// the projects left out, so only a list that left none out reads as
    /// complete.
    fn validate(self) -> SyncProjects {
        let listed = self.projects.len();
        let projects: Vec<SyncProject> = self
            .projects
            .into_iter()
            .filter_map(|entry| {
                let project: SyncProjectField = serde_json::from_value(entry).ok()?;
                if !is_sync_project(&project.key) {
                    return None;
                }

                Some(SyncProject {
                    name: display_text(&project.name, MAX_SYNC_PROJECT_CHARS)
                        .unwrap_or_else(|| project.key.clone()),
                    repository: project.repository.and_then(|repository| {
                        display_text(&repository, MAX_SYNC_REPOSITORY_CHARS)
                    }),
                    key: project.key,
                })
            })
            .collect();
        let dropped = u64::try_from(listed.saturating_sub(projects.len())).unwrap_or(u64::MAX);

        SyncProjects {
            more_projects: self.more_projects.saturating_add(dropped),
            projects,
        }
    }
}

/// One entry of the `projects` list of a project answer.
#[derive(Deserialize)]
struct SyncProjectField {
    key: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    repository: Option<String>,
}

/// Body of a successful `POST /api/v1/sync/work`.
#[derive(Deserialize)]
struct SyncStartBody {
    claim_id: String,
    #[serde(default)]
    created: bool,
    /// Read entry by entry, so one entry Agentty cannot read does not undo
    /// a start the platform completed.
    #[serde(default)]
    in_progress: serde_json::Value,
    task: SyncTaskField,
}

impl SyncStartBody {
    /// Checks the claim and the task, and keeps the other tasks in
    /// progress that parse and whose text the terminal can show.
    fn validate(self, base_url: &str) -> Result<SyncStart, SyncError> {
        let is_claim = !self.claim_id.is_empty()
            && self.claim_id.chars().count() <= MAX_SYNC_CLAIM_CHARS
            && self
                .claim_id
                .chars()
                .all(|character| !character.is_control());
        if !is_claim {
            return Err(invalid_sync_response());
        }
        let entries = match self.in_progress {
            serde_json::Value::Array(entries) => entries,
            _ => Vec::new(),
        };
        let in_progress = entries
            .into_iter()
            .filter_map(|entry| {
                let work: SyncInProgressField = serde_json::from_value(entry).ok()?;

                Some(SyncWorkInProgress {
                    last_activity_at_ms: work.last_activity_at_ms,
                    number: work.number,
                    session: session_label_text(work.session.as_deref()),
                    title: display_text(&work.title, platform_sync::MAX_TITLE_CHARS)?,
                })
            })
            .take(MAX_SYNC_IN_PROGRESS)
            .collect();

        Ok(SyncStart {
            claim_id: ClaimId::new(self.claim_id),
            created: self.created,
            in_progress,
            task: self.task.validate(base_url)?,
        })
    }
}

/// The `task` object of Sync answers.
#[derive(Deserialize)]
struct SyncTaskField {
    #[serde(default)]
    acceptance_criteria: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    brief: Option<String>,
    #[serde(default)]
    depends_on: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    human_input: Option<serde_json::Value>,
    #[serde(default)]
    links: Option<Vec<serde_json::Value>>,
    /// Read on its own, so a milestone Agentty cannot use leaves the task
    /// without one rather than failing the answer.
    #[serde(default)]
    milestone: Option<serde_json::Value>,
    number: u64,
    project: String,
    title: String,
    #[serde(default)]
    url: Option<String>,
}

impl SyncTaskField {
    /// Checks that the project is safe in a request path and the title fit
    /// for the terminal, keeps the page only when it is one of the
    /// platform's own, and keeps the milestone and context only when they fit
    /// the contract.
    fn validate(self, base_url: &str) -> Result<SyncTask, SyncError> {
        let title = display_text(&self.title, platform_sync::MAX_TITLE_CHARS);
        let (true, Some(title)) = (is_sync_project(&self.project) && self.number > 0, title) else {
            return Err(invalid_sync_response());
        };
        let url = validate_task_url(self.url, base_url);
        let milestone = self.milestone.and_then(|milestone| {
            let milestone = sync_milestone(milestone);
            if milestone.is_none() {
                tracing::warn!(
                    task = self.number,
                    "The platform's Sync named a milestone outside its contract; the task is kept \
                     without it"
                );
            }

            milestone
        });
        let context = parse_task_context(
            self.number,
            self.brief.as_deref(),
            self.acceptance_criteria,
            self.depends_on,
            self.links,
            self.human_input,
        );

        Ok(SyncTask {
            context,
            milestone,
            number: self.number,
            project: self.project,
            title,
            url,
        })
    }
}

/// Keeps `url` only when it is a valid page URL under `base_url`.
fn validate_task_url(url: Option<String>, base_url: &str) -> Option<String> {
    url.filter(|url| url.chars().count() <= MAX_SYNC_URL_CHARS)
        .and_then(|url| parse_page_url(&url).ok())
        .filter(|url| url.starts_with(&format!("{base_url}/")))
}

/// Normalizes multi-line untrusted text from Sync answers to `\n`, drops
/// hidden characters, and caps to `max_chars`.
fn clean_multiline_text(text: &str, max_chars: usize) -> String {
    let normalized = text.replace("\r\n", "\n");
    let cleaned: String = normalized
        .chars()
        .filter_map(|character| match character {
            '\n' | '\r' | '\u{0085}' | '\u{2028}' | '\u{2029}' => Some('\n'),
            '\t' => Some(' '),
            character if is_hidden_character(character) => None,
            character => Some(character),
        })
        .collect();

    cleaned
        .trim()
        .chars()
        .take(max_chars)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Builds a bounded cleaned [`TaskContext`] of task `number` when any context
/// field was sent.
fn parse_task_context(
    number: u64,
    brief: Option<&str>,
    acceptance_criteria: Option<Vec<serde_json::Value>>,
    depends_on: Option<Vec<serde_json::Value>>,
    links: Option<Vec<serde_json::Value>>,
    human_input: Option<serde_json::Value>,
) -> Option<TaskContext> {
    if brief.is_none()
        && acceptance_criteria.is_none()
        && depends_on.is_none()
        && links.is_none()
        && human_input.is_none()
    {
        return None;
    }

    let brief = brief.map_or_default(|raw| clean_multiline_text(raw, TaskContext::MAX_BRIEF_CHARS));
    let acceptance_criteria = acceptance_criteria
        .unwrap_or_default()
        .into_iter()
        .filter_map(|value| {
            value
                .as_str()
                .and_then(|raw| display_text(raw, TaskContext::MAX_ACCEPTANCE_CRITERION_CHARS))
        })
        .take(TaskContext::MAX_ACCEPTANCE_CRITERIA)
        .collect();
    let depends_on = depends_on
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| {
            let dep: SyncContextDepField = serde_json::from_value(entry).ok()?;
            if dep.number == 0 {
                return None;
            }
            Some(TaskContextDependency {
                number: dep.number,
                state: display_text(&dep.state, MAX_SYNC_LABEL_CHARS)?,
                title: display_text(&dep.title, TaskContext::MAX_TITLE_CHARS)?,
            })
        })
        .take(TaskContext::MAX_DEPENDS_ON)
        .collect();
    let links = links
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| {
            let link: SyncContextLinkField = serde_json::from_value(entry).ok()?;
            Some(TaskContextLink {
                label: link
                    .label
                    .as_deref()
                    .and_then(|raw| display_text(raw, TaskContext::MAX_LINK_LABEL_CHARS)),
                target: display_text(&link.target, TaskContext::MAX_LINK_TARGET_CHARS)?,
            })
        })
        .take(TaskContext::MAX_LINKS)
        .collect();
    let human_input = human_input.and_then(|entry| {
        let input: SyncContextHumanInputField = serde_json::from_value(entry).ok()?;
        let recorded_by = display_text(&input.recorded_by, TaskContext::MAX_LOGIN_CHARS)?;
        let text = clean_multiline_text(&input.text, TaskContext::MAX_HUMAN_INPUT_TEXT_CHARS);

        Some(TaskContextHumanInput {
            recorded_at_ms: input.recorded_at_ms,
            recorded_by,
            text,
        })
    });

    Some(TaskContext {
        acceptance_criteria,
        brief,
        depends_on,
        human_input,
        links,
        number: Some(number),
    })
}

/// One dependency entry inside a start answer's `task.depends_on`.
#[derive(Deserialize)]
struct SyncContextDepField {
    number: u64,
    state: String,
    title: String,
}

/// One link entry inside a start answer's `task.links`.
#[derive(Deserialize)]
struct SyncContextLinkField {
    #[serde(default)]
    label: Option<String>,
    target: String,
}

/// Recorded owner human input inside a start answer's `task.human_input`.
#[derive(Deserialize)]
struct SyncContextHumanInputField {
    recorded_at_ms: u64,
    recorded_by: String,
    text: String,
}

/// Body of `POST /api/v1/sync/projects/{project}/mcp-token`.
#[derive(Deserialize)]
struct SyncMcpGrantBody {
    expires_at_ms: u64,
    mcp_url: String,
    token: String,
}

impl SyncMcpGrantBody {
    fn validate(self) -> Result<SyncMcpGrant, SyncError> {
        let mcp_url = parse_platform_url(&self.mcp_url).map_err(|_| invalid_sync_response())?;
        if !self.token.starts_with("ags_") || self.token.len() <= 4 || self.expires_at_ms == 0 {
            return Err(invalid_sync_response());
        }

        Ok(SyncMcpGrant {
            expires_at_ms: self.expires_at_ms,
            mcp_url,
            token: SyncMcpToken::new(self.token),
        })
    }
}

/// Body of `GET /api/v1/sync/projects/{project}/queue`.
#[derive(Deserialize)]
struct SyncQueueBody {
    #[serde(default)]
    blocked: Vec<serde_json::Value>,
    #[serde(default)]
    in_progress: Vec<serde_json::Value>,
    more_blocked: u64,
    more_in_progress: u64,
    more_owner_queue: u64,
    more_ready: u64,
    #[serde(default)]
    owner_queue: Vec<serde_json::Value>,
    project: String,
    #[serde(default)]
    ready: Vec<serde_json::Value>,
}

impl SyncQueueBody {
    /// Validates the queue envelope and filters each list entry by entry.
    fn validate(self, base_url: &str) -> Result<SyncQueue, SyncError> {
        if !is_sync_project(&self.project) {
            return Err(invalid_sync_response());
        }
        let (ready, dropped_ready) =
            parse_queue_list(self.ready, |entry| parse_ready_item(entry, base_url));
        let (in_progress, dropped_in_progress) = parse_queue_list(self.in_progress, |entry| {
            parse_in_progress_item(entry, base_url)
        });
        let (blocked, dropped_blocked) =
            parse_queue_list(self.blocked, |entry| parse_blocked_item(entry, base_url));
        let (owner_queue, dropped_owner) =
            parse_queue_list(self.owner_queue, |entry| parse_owner_item(entry, base_url));

        Ok(SyncQueue {
            blocked,
            in_progress,
            more_blocked: self.more_blocked.saturating_add(dropped_blocked),
            more_in_progress: self.more_in_progress.saturating_add(dropped_in_progress),
            more_owner_queue: self.more_owner_queue.saturating_add(dropped_owner),
            more_ready: self.more_ready.saturating_add(dropped_ready),
            owner_queue,
            project: self.project,
            ready,
        })
    }
}

/// Parses raw queue JSON items one by one, counting dropped entries.
fn parse_queue_list<T>(
    entries: Vec<serde_json::Value>,
    parse: impl Fn(serde_json::Value) -> Option<T>,
) -> (Vec<T>, u64) {
    let total = entries.len();
    let parsed: Vec<T> = entries.into_iter().filter_map(parse).collect();
    let dropped = u64::try_from(total.saturating_sub(parsed.len())).unwrap_or(u64::MAX);

    (parsed, dropped)
}

#[derive(Deserialize)]
struct SyncQueueMilestoneField {
    number: u64,
    title: String,
}

impl SyncQueueMilestoneField {
    fn validate(self) -> Option<SyncQueueMilestone> {
        if self.number == 0 {
            return None;
        }

        Some(SyncQueueMilestone {
            number: self.number,
            title: display_text(&self.title, TaskMilestone::MAX_TITLE_CHARS)?,
        })
    }
}

#[derive(Deserialize)]
struct SyncHumanInputGateField {
    what: String,
    when: String,
}

#[derive(Deserialize)]
struct SyncQueueReadyField {
    #[serde(default)]
    human_input_required: Option<SyncHumanInputGateField>,
    kind: String,
    milestone: SyncQueueMilestoneField,
    number: u64,
    #[serde(default)]
    repository: Option<String>,
    title: String,
    #[serde(default)]
    url: Option<String>,
}

fn parse_ready_item(entry: serde_json::Value, base_url: &str) -> Option<SyncQueueReadyItem> {
    let item: SyncQueueReadyField = serde_json::from_value(entry).ok()?;
    if item.number == 0 {
        return None;
    }

    Some(SyncQueueReadyItem {
        human_input_required: item.human_input_required.and_then(|gate| {
            Some(SyncHumanInputGate {
                what: display_text(&gate.what, MAX_SYNC_WHAT_CHARS)?,
                when: display_text(&gate.when, MAX_SYNC_LABEL_CHARS)?,
            })
        }),
        kind: display_text(&item.kind, MAX_SYNC_LABEL_CHARS)?,
        milestone: item.milestone.validate()?,
        number: item.number,
        repository: item
            .repository
            .as_deref()
            .and_then(|repo| display_text(repo, MAX_SYNC_REPOSITORY_CHARS)),
        title: display_text(&item.title, platform_sync::MAX_TITLE_CHARS)?,
        url: validate_task_url(item.url, base_url),
    })
}

#[derive(Deserialize)]
struct SyncQueueInProgressField {
    holder: SyncHolderField,
    milestone: SyncQueueMilestoneField,
    number: u64,
    #[serde(default)]
    repository: Option<String>,
    #[serde(default)]
    stale: bool,
    title: String,
    #[serde(default)]
    url: Option<String>,
}

fn parse_in_progress_item(
    entry: serde_json::Value,
    base_url: &str,
) -> Option<SyncQueueInProgressItem> {
    let item: SyncQueueInProgressField = serde_json::from_value(entry).ok()?;
    if item.number == 0 {
        return None;
    }

    Some(SyncQueueInProgressItem {
        holder: SyncHolder {
            last_activity_at_ms: item.holder.last_activity_at_ms,
            session: session_label_text(item.holder.session.as_deref()),
        },
        milestone: item.milestone.validate()?,
        number: item.number,
        repository: item
            .repository
            .as_deref()
            .and_then(|repo| display_text(repo, MAX_SYNC_REPOSITORY_CHARS)),
        stale: item.stale,
        title: display_text(&item.title, platform_sync::MAX_TITLE_CHARS)?,
        url: validate_task_url(item.url, base_url),
    })
}

#[derive(Deserialize)]
struct SyncQueueBlockedField {
    #[serde(default)]
    broken: Vec<u64>,
    milestone: SyncQueueMilestoneField,
    number: u64,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    repository: Option<String>,
    title: String,
    #[serde(default)]
    url: Option<String>,
}

fn parse_blocked_item(entry: serde_json::Value, base_url: &str) -> Option<SyncQueueBlockedItem> {
    let item: SyncQueueBlockedField = serde_json::from_value(entry).ok()?;
    if item.number == 0 {
        return None;
    }

    Some(SyncQueueBlockedItem {
        broken: item.broken,
        milestone: item.milestone.validate()?,
        number: item.number,
        reason: item
            .reason
            .as_deref()
            .and_then(|reason| display_text(reason, MAX_SYNC_REASON_CHARS)),
        repository: item
            .repository
            .as_deref()
            .and_then(|repo| display_text(repo, MAX_SYNC_REPOSITORY_CHARS)),
        title: display_text(&item.title, platform_sync::MAX_TITLE_CHARS)?,
        url: validate_task_url(item.url, base_url),
    })
}

#[derive(Deserialize)]
struct SyncQueueOwnerField {
    #[serde(default)]
    holds_up: Option<u64>,
    level: String,
    milestone: SyncQueueMilestoneField,
    number: u64,
    #[serde(default)]
    repository: Option<String>,
    title: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    what: Option<String>,
    #[serde(default)]
    when: Option<String>,
}

fn parse_owner_item(entry: serde_json::Value, base_url: &str) -> Option<SyncQueueOwnerItem> {
    let item: SyncQueueOwnerField = serde_json::from_value(entry).ok()?;
    if item.number == 0 {
        return None;
    }

    Some(SyncQueueOwnerItem {
        holds_up: item.holds_up,
        level: display_text(&item.level, MAX_SYNC_LABEL_CHARS)?,
        milestone: item.milestone.validate()?,
        number: item.number,
        repository: item
            .repository
            .as_deref()
            .and_then(|repo| display_text(repo, MAX_SYNC_REPOSITORY_CHARS)),
        title: display_text(&item.title, platform_sync::MAX_TITLE_CHARS)?,
        url: validate_task_url(item.url, base_url),
        what: item
            .what
            .as_deref()
            .and_then(|what| display_text(what, MAX_SYNC_WHAT_CHARS)),
        when: item
            .when
            .as_deref()
            .and_then(|when| display_text(when, MAX_SYNC_LABEL_CHARS)),
    })
}

/// The `milestone` object of a Sync task.
#[derive(Deserialize)]
struct SyncMilestoneField {
    #[serde(default)]
    goal: String,
    number: u64,
    title: String,
}

/// Returns the milestone `value` names when it fits the contract: a
/// positive number, a title of 1 to 200 characters with something
/// printable, and a goal of at most 4,000 characters. `None` means the
/// task has no milestone. The title is made fit for the terminal; the goal,
/// which only a prompt shows, is kept as sent, since the prompt fences and
/// neutralizes all of the milestone's text.
fn sync_milestone(value: serde_json::Value) -> Option<TaskMilestone> {
    let milestone: SyncMilestoneField = serde_json::from_value(value).ok()?;
    let title_chars = milestone.title.chars().count();
    let is_valid = milestone.number > 0
        && (1..=TaskMilestone::MAX_TITLE_CHARS).contains(&title_chars)
        && milestone.goal.chars().count() <= TaskMilestone::MAX_GOAL_CHARS;
    if !is_valid {
        return None;
    }

    Some(TaskMilestone {
        goal: milestone.goal,
        number: milestone.number,
        title: display_text(&milestone.title, TaskMilestone::MAX_TITLE_CHARS)?,
    })
}

/// One entry of the `in_progress` list of a start answer.
#[derive(Deserialize)]
struct SyncInProgressField {
    last_activity_at_ms: u64,
    number: u64,
    #[serde(default)]
    session: Option<String>,
    title: String,
}

/// Body of an unsuccessful Sync answer.
#[derive(Default, Deserialize)]
struct SyncErrorBody {
    #[serde(default)]
    answers: Vec<ChangedAnswerField>,
    #[serde(default)]
    error: String,
    #[serde(default)]
    holder: Option<SyncHolderField>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    task: Option<SyncTaskField>,
}

/// One of the `answers` of a `decision_changed` answer.
#[derive(Deserialize)]
struct ChangedAnswerField {
    answer: String,
    question: String,
}

/// The `holder` object of a `task_in_progress` answer.
#[derive(Deserialize)]
struct SyncHolderField {
    last_activity_at_ms: u64,
    #[serde(default)]
    session: Option<String>,
}

#[cfg(test)]
#[path = "platform_test.rs"]
mod tests;
