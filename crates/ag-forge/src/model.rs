//! Shared forge review-request types.

use std::fmt;
use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;

use url::Url;

/// Prefix for the per-operation identity marker Agentty appends to review
/// thread replies.
pub const AGENTTY_REVIEW_REPLY_MARKER_PREFIX: &str = "<!-- agentty review resolution:";

/// Shared forge family enum reused by persistence and forge adapters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ForgeKind {
    /// GitHub-hosted pull requests.
    GitHub,
    /// GitLab-hosted merge requests.
    GitLab,
}

impl ForgeKind {
    /// Returns the user-facing forge name.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
        }
    }

    /// Returns the CLI executable name used for this forge.
    pub fn cli_name(self) -> &'static str {
        match self {
            Self::GitHub => "gh",
            Self::GitLab => "glab",
        }
    }

    /// Returns the login command users should run to authorize forge access.
    pub fn auth_login_command(self) -> &'static str {
        match self {
            Self::GitHub => "gh auth login",
            Self::GitLab => "glab auth login",
        }
    }

    /// Returns the persisted string representation for this forge kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
        }
    }

    /// Returns the forge-native review-request noun shown in user-facing copy.
    pub fn review_request_name(self) -> &'static str {
        match self {
            Self::GitHub => "pull request",
            Self::GitLab => "merge request",
        }
    }

    /// Returns the short UI indicator label for one review request.
    pub fn review_request_short_name(self) -> &'static str {
        match self {
            Self::GitHub => "PR",
            Self::GitLab => "MR",
        }
    }
}

impl fmt::Display for ForgeKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ForgeKind {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "GitHub" => Ok(Self::GitHub),
            "GitLab" => Ok(Self::GitLab),
            _ => Err(format!("Unknown review-request forge: {value}")),
        }
    }
}

/// Returns whether `host` is the GitHub hostname, `github.com`.
///
/// No other host counts: `gh` is given the remote host unchanged, and it
/// knows `github.com` and GitHub Enterprise Server hosts but not the
/// subdomains of `github.com`, such as `ssh.github.com`.
pub fn is_github_host(host: &str) -> bool {
    host == "github.com"
}

/// Returns whether `host` looks like one GitLab instance hostname.
pub fn is_gitlab_host(host: &str) -> bool {
    host == "gitlab.com"
        || host.ends_with(".gitlab.com")
        || host.starts_with("gitlab.")
        || host.contains(".gitlab.")
}

/// Normalized remote lifecycle state for one linked review request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReviewRequestState {
    /// The linked review request is still open.
    Open,
    /// The linked review request was merged upstream.
    Merged,
    /// The linked review request was closed without merge.
    Closed,
}

impl ReviewRequestState {
    /// Returns the persisted string representation for this remote state.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Merged => "Merged",
            Self::Closed => "Closed",
        }
    }
}

impl fmt::Display for ReviewRequestState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ReviewRequestState {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "Open" => Ok(Self::Open),
            "Merged" => Ok(Self::Merged),
            "Closed" => Ok(Self::Closed),
            _ => Err(format!("Unknown review-request state: {value}")),
        }
    }
}

/// Normalized remote summary for one linked review request.
///
/// Local session lifecycle transitions such as `Rebasing`, `Done`, and
/// `Canceled` retain this metadata so the session can continue to reference the
/// same remote review request. Remote terminal outcomes are stored in
/// `state` instead of clearing the link; only an explicit unlink action or
/// session deletion should remove this metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewRequestSummary {
    /// Provider display id such as GitHub `#123`.
    pub display_id: String,
    /// Forge family that owns the linked review request.
    pub forge_kind: ForgeKind,
    /// Source branch published for review.
    pub source_branch: String,
    /// Latest normalized remote lifecycle state.
    pub state: ReviewRequestState,
    /// Provider-specific condensed status text for UI display.
    pub status_summary: Option<String>,
    /// Target branch receiving the review request.
    pub target_branch: String,
    /// Remote review-request title.
    pub title: String,
    /// Browser-openable review-request URL.
    pub web_url: String,
}

impl ReviewRequestSummary {
    /// Status-summary component persisted for a GitHub PR whose checks pass
    /// and that the viewer may merge by bypassing branch protections: either
    /// only an approval is missing, or a conflict-free draft has no unresolved
    /// review threads.
    pub const GITHUB_BYPASS_READY_STATUS_COMPONENT: &str = "PR ready with bypass";
    /// Status-summary component persisted for a GitHub PR waiting in its base
    /// branch's merge queue at the latest forge refresh.
    pub const GITHUB_MERGE_QUEUE_STATUS_COMPONENT: &str = "In merge queue";
    /// Status-summary component persisted for a GitHub PR with a clean merge
    /// state at the latest forge refresh.
    pub const GITHUB_READY_STATUS_COMPONENT: &str = "PR ready";

    /// Returns whether the latest GitHub refresh marked this open PR ready.
    pub fn is_github_pr_ready(&self) -> bool {
        self.has_open_github_status_component(Self::GITHUB_READY_STATUS_COMPONENT)
    }

    /// Returns whether the latest GitHub refresh marked this open PR ready to
    /// merge by bypassing branch protections.
    pub fn is_github_pr_bypass_ready(&self) -> bool {
        self.has_open_github_status_component(Self::GITHUB_BYPASS_READY_STATUS_COMPONENT)
    }

    /// Returns whether the latest GitHub refresh found this open PR in its
    /// base branch's merge queue.
    pub fn is_github_pr_in_merge_queue(&self) -> bool {
        self.has_open_github_status_component(Self::GITHUB_MERGE_QUEUE_STATUS_COMPONENT)
    }

    /// Returns whether this open GitHub PR status contains `component`.
    fn has_open_github_status_component(&self, component: &str) -> bool {
        self.forge_kind == ForgeKind::GitHub
            && self.state == ReviewRequestState::Open
            && self
                .status_summary
                .as_deref()
                .is_some_and(|summary| summary.split(", ").any(|part| part == component))
    }
}

/// One review request of a branch, as the forge reports it, with its head
/// commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewRequestHead {
    /// Provider display id, GitHub `#123` or GitLab `!123`.
    pub display_id: String,
    /// Full lowercase object ID of the commit the review request shows.
    pub head_commit: String,
    /// Whether the forge shows it as a draft; an answer without the field
    /// is refused.
    pub is_draft: bool,
    /// Its normalized lifecycle state; a closed one with no merge time is
    /// closed.
    pub state: ReviewRequestState,
    /// Branch it asks to merge into: checked to be a name Git accepts as a
    /// branch and reads as nothing else, and otherwise as the forge
    /// answered it.
    pub target_branch: String,
    /// Its title as the forge holds it: untrusted and unbounded, so the
    /// caller cleans and bounds it before showing or storing it.
    pub title: String,
    /// Its address, composed by the adapter from the remote and the number,
    /// never taken from the forge.
    pub web_url: String,
}

/// Boxed async result used by review-request trait methods.
pub type ForgeFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Normalized repository remote metadata for one supported forge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ForgeRemote {
    /// Forge family inferred from the repository remote.
    pub forge_kind: ForgeKind,
    /// Forge hostname used for browser and API calls.
    ///
    /// HTTPS remotes keep any explicit web/API port, while SSH transport ports
    /// are stripped during remote normalization.
    pub host: String,
    /// Repository namespace or owner path.
    pub namespace: String,
    /// Repository name without a trailing `.git` suffix.
    pub project: String,
    /// Credential-free remote URL suitable for display and diagnostics.
    pub repo_url: String,
    /// Browser-openable repository URL derived from the remote.
    pub web_url: String,
}

impl ForgeRemote {
    /// Returns the `<namespace>/<project>` path used by forge CLIs and URLs.
    pub fn project_path(&self) -> String {
        format!("{}/{}", self.namespace, self.project)
    }

    /// Returns the address of the review request `display_id` names in this
    /// remote's repository, composed from the repository's web address and
    /// the number, never taken from the forge: GitHub `#12` or GitLab `!12`.
    /// Returns `None` for another forge's sign, or for anything after the
    /// sign other than one to twenty digits, as many as a `u64` holds.
    #[must_use]
    pub fn review_request_url(&self, display_id: &str) -> Option<String> {
        let sign = match self.forge_kind {
            ForgeKind::GitHub => '#',
            ForgeKind::GitLab => '!',
        };
        let number = display_id.strip_prefix(sign)?;
        let is_number =
            (1..=20).contains(&number.len()) && number.bytes().all(|byte| byte.is_ascii_digit());

        is_number.then(|| self.review_request_number_url(number))
    }

    /// Returns the browser-openable URL that starts one new pull request or
    /// review request for `source_branch` into `target_branch`.
    ///
    /// # Errors
    /// Returns [`ReviewRequestError::OperationFailed`] when the stored
    /// repository web URL is invalid or cannot be converted into a forge
    /// review-request creation URL.
    pub fn review_request_creation_url(
        &self,
        source_branch: &str,
        target_branch: &str,
    ) -> Result<String, ReviewRequestError> {
        match self.forge_kind {
            ForgeKind::GitHub => {
                Self::github_review_request_creation_url(self, source_branch, target_branch)
            }
            ForgeKind::GitLab => {
                Self::gitlab_review_request_creation_url(self, source_branch, target_branch)
            }
        }
    }

    /// Returns the address of the review request numbered `number` in this
    /// remote's repository.
    pub(crate) fn review_request_number_url(&self, number: impl fmt::Display) -> String {
        match self.forge_kind {
            ForgeKind::GitHub => format!("{}/pull/{number}", self.web_url),
            ForgeKind::GitLab => format!("{}/-/merge_requests/{number}", self.web_url),
        }
    }

    /// Builds one GitHub compare URL that opens the new pull-request flow.
    fn github_review_request_creation_url(
        remote: &ForgeRemote,
        source_branch: &str,
        target_branch: &str,
    ) -> Result<String, ReviewRequestError> {
        let mut url = Self::parsed_remote_web_url(remote)?;
        let compare_target = if target_branch.trim().is_empty() {
            source_branch.to_string()
        } else {
            format!("{target_branch}...{source_branch}")
        };

        {
            let mut path_segments = url
                .path_segments_mut()
                .map_err(|()| Self::invalid_web_url_error(remote))?;
            path_segments.pop_if_empty();
            path_segments.push("compare");
            path_segments.push(&compare_target);
        }

        url.query_pairs_mut().append_pair("expand", "1");

        Ok(url.into())
    }

    /// Builds one GitLab URL that opens the new merge-request flow.
    fn gitlab_review_request_creation_url(
        remote: &ForgeRemote,
        source_branch: &str,
        target_branch: &str,
    ) -> Result<String, ReviewRequestError> {
        let mut url = Self::parsed_remote_web_url(remote)?;

        {
            let mut path_segments = url
                .path_segments_mut()
                .map_err(|()| Self::invalid_web_url_error(remote))?;
            path_segments.pop_if_empty();
            path_segments.push("-");
            path_segments.push("merge_requests");
            path_segments.push("new");
        }

        url.query_pairs_mut()
            .append_pair("merge_request[source_branch]", source_branch)
            .append_pair("merge_request[target_branch]", target_branch);

        Ok(url.into())
    }

    /// Parses the stored repository web URL for one forge remote.
    fn parsed_remote_web_url(remote: &ForgeRemote) -> Result<Url, ReviewRequestError> {
        Url::parse(&remote.web_url).map_err(|_| Self::invalid_web_url_error(remote))
    }

    /// Returns one normalized invalid-remote-url error for review-request
    /// links.
    fn invalid_web_url_error(remote: &ForgeRemote) -> ReviewRequestError {
        ReviewRequestError::OperationFailed {
            forge_kind: remote.forge_kind,
            message: format!(
                "repository remote is missing a valid web URL: `{}`",
                remote.web_url
            ),
        }
    }
}

/// One inline review comment emitted by a reviewer on a forge review thread.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewComment {
    /// Forge author login or display name.
    pub author: String,
    /// Whether the forge reports that the authenticated user authored this
    /// comment.
    pub authored_by_current_user: bool,
    /// Markdown body as authored on the forge.
    pub body: String,
}

impl ReviewComment {
    /// Returns whether this comment ends with an Agentty reply marker.
    pub fn is_agentty_reply(&self) -> bool {
        if !self.authored_by_current_user {
            return false;
        }
        let Some((reply, marker)) = self.body.rsplit_once(AGENTTY_REVIEW_REPLY_MARKER_PREFIX)
        else {
            return false;
        };
        let Some(reply_token) = marker.strip_suffix(" -->") else {
            return false;
        };

        reply.ends_with("\n\n") && Self::is_uuid_like(reply_token)
    }

    /// Returns whether `value` has the canonical hyphenated UUID shape used for
    /// review-reply tokens.
    fn is_uuid_like(value: &str) -> bool {
        const GROUP_LENGTHS: [usize; 5] = [8, 4, 4, 4, 12];

        value
            .split('-')
            .map(str::as_bytes)
            .zip(GROUP_LENGTHS)
            .all(|(group, expected_length)| {
                group.len() == expected_length && group.iter().all(u8::is_ascii_hexdigit)
            })
            && value.matches('-').count() == GROUP_LENGTHS.len() - 1
    }
}

/// Diff side used to anchor one inline review-thread comment.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ReviewCommentAnchorSide {
    /// A file-level thread that is not attached to a specific diff line.
    File,
    /// A thread anchored to the new/right side of the diff.
    New,
    /// A thread anchored to the old/left side of the diff.
    Old,
}

/// One review thread anchored to a line of the review request diff.
///
/// Threads group chronological `comments` that share the same anchor. Agentty
/// renders these in session review-comment views, grouped by file and sorted
/// by `(path, line)` before display. Session-linked review workflows also use
/// the native `id` to reply and resolve a thread after its fix is pushed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewCommentThread {
    /// Diff side used with `line` when placing this thread inline.
    pub anchor_side: ReviewCommentAnchorSide,
    /// Chronological reviewer comments attached to this thread.
    pub comments: Vec<ReviewComment>,
    /// Opaque forge-native thread identifier used for replies and resolution.
    pub id: String,
    /// Whether newer changes made the thread's original diff position stale,
    /// when the forge exposes that state.
    pub is_outdated: Option<bool>,
    /// Whether the thread has been marked resolved on the forge.
    pub is_resolved: bool,
    /// Anchor line number on `anchor_side`, when the forge exposes one.
    pub line: Option<u32>,
    /// File path the thread is anchored to, relative to the repository root.
    pub path: String,
    /// Optional first line for a multi-line thread on `anchor_side`.
    pub start_line: Option<u32>,
}

impl ReviewCommentThread {
    /// Returns whether this thread has an unaddressed reviewer message.
    ///
    /// Outdated threads remain actionable because their forge-native thread
    /// identifiers survive after their original line anchors become stale. An
    /// unresolved thread whose latest comment is an Agentty reply becomes
    /// actionable again when a reviewer adds a follow-up comment.
    pub fn is_actionable(&self) -> bool {
        !self.is_resolved && !self.is_addressed_by_agentty()
    }

    /// Returns whether Agentty authored the latest comment on this unresolved
    /// thread.
    pub fn is_addressed_by_agentty(&self) -> bool {
        !self.is_resolved
            && self
                .comments
                .last()
                .is_some_and(ReviewComment::is_agentty_reply)
    }
}

/// Full review-comments payload captured for one review request.
///
/// Separates forge-native `threads` (anchored to a file + line) from
/// `pr_level_comments` (review-request-wide discussion comments that do not
/// anchor to the diff). The UI renders the two categories side-by-side with a
/// synthetic "General discussion" entry on top of the comments file tree.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ReviewCommentSnapshot {
    /// Chronological review-request-wide comments that do not anchor to a file
    /// or line.
    pub pr_level_comments: Vec<ReviewComment>,
    /// Inline threads grouped by the file and line they are anchored to.
    pub threads: Vec<ReviewCommentThread>,
}

/// One failed check or commit status reported for a review-request head.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewCheckFailure {
    /// Forge-reported check, job, or status-context name.
    pub name: String,
    /// Normalized failure label such as `Failure` or `Timed out`.
    pub outcome: String,
    /// Forge id of the workflow run or pipeline whose failed jobs
    /// [`ReviewRequestClient::rerun_failed_checks`](crate::ReviewRequestClient::rerun_failed_checks)
    /// can rerun, or `None` when the forge cannot rerun this check that way.
    pub rerun_id: Option<String>,
    /// Browser-openable details URL, when the forge reports one.
    pub web_url: Option<String>,
}

/// Why a completed check holds a review request back without failing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReviewCheckHoldReason {
    /// The check was cancelled, or went stale before it completed.
    Cancelled,
    /// The check waits for a person to act, or completed in a way the
    /// adapter does not know, so a person must look at it.
    WaitsForPerson,
}

/// One completed check that neither succeeded, failed, nor was skipped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewCheckHold {
    /// Forge-reported check, job, or status-context name.
    pub name: String,
    /// Why the check holds the review request back.
    pub reason: ReviewCheckHoldReason,
    /// Browser-openable details URL, when the forge reports one.
    pub web_url: Option<String>,
}

/// Conditions on one open review request that may need follow-up work.
///
/// Adapters report normalized forge facts only; hosts decide whether and when
/// to act on them. A review request is green only when
/// `succeeded_check_count` is above zero and `failed_checks`,
/// `has_pending_checks`, and `held_checks` report nothing; skipped and
/// neutral checks beside a succeeded one change nothing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ReviewRequestAttention {
    /// Completed checks that failed for `head_commit`.
    ///
    /// Checks reported by a trusted review bot are omitted: that bot's
    /// findings arrive as its review threads, so they are addressed once,
    /// through those threads.
    pub failed_checks: Vec<ReviewCheckFailure>,
    /// Whether the forge reports conflicts with the target branch.
    pub has_merge_conflict: bool,
    /// Whether every check the forge shows for `head_commit` was skipped
    /// or completed neutral; `false` when it shows none.
    pub has_only_skipped_checks: bool,
    /// Whether any check for `head_commit` is still queued or running,
    /// including checks reported by trusted review bots.
    pub has_pending_checks: bool,
    /// Commit at the head of the source branch as seen by the forge.
    pub head_commit: String,
    /// Completed checks for `head_commit` that were cancelled or wait for a
    /// person, including checks reported by trusted review bots.
    pub held_checks: Vec<ReviewCheckHold>,
    /// Unresolved threads whose latest trusted comment awaits a response.
    /// Trusted authors are the authenticated user, anyone the forge reports
    /// with write-level project membership, and the review bots the caller
    /// trusts. Comments from other authors are omitted and never decide
    /// whether a thread needs a response.
    pub review_threads: Vec<ReviewCommentThread>,
    /// Number of checks for `head_commit` that completed successfully,
    /// including checks reported by trusted review bots.
    pub succeeded_check_count: usize,
}

/// Input required to create a review request on one forge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreateReviewRequestInput {
    /// Optional body or description submitted with the review request.
    pub body: Option<String>,
    /// Source branch that should be reviewed.
    pub source_branch: String,
    /// Target branch that receives the review request.
    pub target_branch: String,
    /// Title shown in the forge review-request UI.
    pub title: String,
    /// Whether the request is a graph node's rather than the session's own.
    /// Before the first node call for a host, the GitLab adapter checks the
    /// versions of the server and of `glab` that node calls were checked
    /// against; the session's own request is never gated. A GitLab merge
    /// request of a node also keeps its source branch when it merges;
    /// GitHub ignores this.
    pub for_graph_node: bool,
}

/// Current remote review-request title and description.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewRequestMetadata {
    /// Current body or description.
    pub body: String,
    /// Current title.
    pub title: String,
}

/// One review-request field update guarded by the remote value used during
/// semantic reconciliation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewRequestMetadataFieldUpdate {
    /// Remote value read before semantic reconciliation.
    pub current: String,
    /// Reconciled value to publish if the remote field is still unchanged.
    pub desired: String,
}

/// Input required to conditionally update reconciled review-request metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateReviewRequestInput {
    /// Optional description update.
    pub body: Option<ReviewRequestMetadataFieldUpdate>,
    /// Optional title update.
    pub title: Option<ReviewRequestMetadataFieldUpdate>,
}

/// How [`ReviewRequestClient::merge_review_request`](crate::ReviewRequestClient::merge_review_request)
/// merges a review request, matching the readiness its latest refresh
/// reported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReviewRequestMergeMode {
    /// Merges a pull request whose status is
    /// [`ReviewRequestSummary::GITHUB_BYPASS_READY_STATUS_COMPONENT`] by
    /// bypassing its branch protections with the viewer's administrator
    /// rights, which also skips a merge queue.
    Bypass,
    /// Merges a pull request whose status is
    /// [`ReviewRequestSummary::GITHUB_READY_STATUS_COMPONENT`], or adds it
    /// to the merge queue its base branch requires.
    Ready,
}

/// Input required to merge one open review request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MergeReviewRequestInput {
    /// Provider display id such as GitHub `#123`.
    pub display_id: String,
    /// Commit the review request's head must be at, such as the session
    /// branch's local head; `None` accepts the head the forge reports.
    pub expected_head_commit: Option<String>,
    /// Readiness the caller saw and the merge requires.
    pub mode: ReviewRequestMergeMode,
}

/// Result of one merge attempt that reached the forge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReviewRequestMergeOutcome {
    /// The review request merged into its target branch.
    Merged {
        /// Commit the merge created on the target branch, when the forge
        /// reports it.
        merge_commit: Option<String>,
    },
    /// The review request waits in its target branch's merge queue, or is
    /// set to join it once the forge's requirements pass.
    Queued,
    /// The forge state no longer allows the requested merge, so nothing was
    /// changed.
    Refused {
        /// Plain-language reason, such as a newer commit or a failing check.
        reason: String,
    },
}

/// Review requests to link into one forge stack.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkStackInput {
    /// Branch the bottom review request of the stack targets.
    pub base_branch: String,
    /// Display ids of the review requests, bottom to top; at least two.
    pub display_ids: Vec<String>,
}

/// Why a stack link was not made.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StackUnavailable {
    /// The forge CLI lacks the extension that links stacks.
    ExtensionMissing,
    /// The forge does not offer stacks for this repository.
    NotEnabled,
    /// The forge has no stacks at all.
    ForgeNotSupported,
    /// The forge CLI refused the link for another reason.
    Refused {
        /// One line of the forge CLI's explanation, without escape
        /// sequences or control characters and at most 200 characters. It
        /// can carry text the forge chose, so show it only as untrusted
        /// display text.
        reason: String,
    },
}

/// Result of one stack link attempt that passed authentication.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StackLinkOutcome {
    /// The review requests form one stack on the forge.
    Linked {
        /// The forge's stack number, when the CLI reports one.
        stack_number: Option<u64>,
    },
    /// No stack was linked; publishing goes on without one.
    Unavailable(StackUnavailable),
}

/// Review-request failures normalized for actionable UI messaging.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReviewRequestError {
    /// The required forge CLI is not available on the user's machine.
    CliNotInstalled {
        /// Forge family whose CLI is unavailable.
        forge_kind: ForgeKind,
    },
    /// The forge CLI is installed but not authorized for the target host.
    AuthenticationRequired {
        /// Forge family that reported the authentication failure.
        forge_kind: ForgeKind,
        /// Forge host the CLI attempted to access.
        host: String,
        /// Original CLI error detail captured from stdout or stderr.
        detail: Option<String>,
    },
    /// The forge host from the repository remote could not be resolved.
    HostResolutionFailed {
        /// Forge family inferred from the repository remote.
        forge_kind: ForgeKind,
        /// Hostname that could not be resolved.
        host: String,
    },
    /// The repository remote does not map to a supported forge.
    UnsupportedRemote {
        /// Repository remote URL that could not be classified.
        repo_url: String,
    },
    /// A forge CLI command ran but failed.
    OperationFailed {
        /// Forge family whose command failed.
        forge_kind: ForgeKind,
        /// Original CLI failure detail.
        message: String,
    },
    /// The forge server or its CLI is older than the version graph-node
    /// calls were checked against, or reports a version that cannot be read.
    UnsupportedVersion {
        /// Forge family whose version was refused.
        forge_kind: ForgeKind,
        /// Which of the two reported the version.
        component: ForgeComponent,
        /// The version as `major.minor.patch`, or `None` when it could not
        /// be read.
        found: Option<String>,
        /// The lowest version accepted, as `major.minor.patch`.
        needed: String,
    },
}

/// The part of a forge setup whose version a node call checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ForgeComponent {
    /// The forge's command-line tool, `glab` for GitLab.
    Cli,
    /// The forge server the repository's host runs.
    Server,
}

impl ReviewRequestError {
    /// Returns actionable user-facing copy for the failure.
    pub fn detail_message(&self) -> String {
        match self {
            Self::CliNotInstalled { forge_kind } => format!(
                "{} review requests require the `{}` CLI.\nInstall `{}` and run `{}`, then retry.",
                forge_kind.display_name(),
                forge_kind.cli_name(),
                forge_kind.cli_name(),
                forge_kind.auth_login_command(),
            ),
            Self::AuthenticationRequired {
                forge_kind,
                host,
                detail,
            } => Self::authentication_required_message(*forge_kind, host, detail.as_deref()),
            Self::HostResolutionFailed { forge_kind, host } => format!(
                "{} review requests could not reach `{host}`.\nCheck the repository remote host \
                 and your network or DNS setup, then retry.",
                forge_kind.display_name(),
            ),
            Self::UnsupportedRemote { repo_url } => format!(
                "Review requests are only supported for GitHub and GitLab remotes.\nThis \
                 repository remote is not supported: `{repo_url}`."
            ),
            Self::OperationFailed {
                forge_kind,
                message,
            } => format!(
                "{} review-request operation failed: {message}",
                forge_kind.display_name()
            ),
            Self::UnsupportedVersion {
                forge_kind,
                component,
                found,
                needed,
            } => {
                let name = match component {
                    ForgeComponent::Cli => format!("`{}`", forge_kind.cli_name()),
                    ForgeComponent::Server => format!("{} server", forge_kind.display_name()),
                };
                let found = match found {
                    Some(found) => format!("found {found}"),
                    None => "its version could not be read".to_string(),
                };

                format!(
                    "Graph node {}s need {name} {needed} or newer, but {found}.\nUpgrade it and \
                     retry.",
                    forge_kind.review_request_name(),
                )
            }
        }
    }

    /// Returns actionable copy for one CLI authentication failure and preserves
    /// the original CLI output when it is available.
    fn authentication_required_message(
        forge_kind: ForgeKind,
        host: &str,
        detail: Option<&str>,
    ) -> String {
        let mut message = format!(
            "{} review requests require local CLI authentication for `{host}`.\nRun `{}` and \
             retry.",
            forge_kind.display_name(),
            forge_kind.auth_login_command(),
        );

        // The trimmed detail never ends with a newline, so the fence always
        // starts on its own line.
        if let Some(detail) = Self::non_empty_detail(detail) {
            // Infallible: writing to a String cannot fail.
            let _ = write!(
                message,
                "\n\nOriginal `{}` error:\n```text\n{detail}\n```",
                forge_kind.cli_name(),
            );
        }

        message
    }

    /// Returns one trimmed CLI error detail when the captured output is not
    /// empty.
    fn non_empty_detail(detail: Option<&str>) -> Option<&str> {
        detail.and_then(|detail| {
            let trimmed_detail = detail.trim();

            (!trimmed_detail.is_empty()).then_some(trimmed_detail)
        })
    }
}

#[cfg(test)]
#[path = "model_test.rs"]
mod tests;
