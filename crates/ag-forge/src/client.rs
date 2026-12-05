//! Public review-request trait boundary and production client wiring.

use std::path::PathBuf;
use std::sync::Arc;

use ag_telemetry::{Context, FutureExt as _, Outcome, Span, TraceContextExt};

use super::{
    CreateReviewRequestInput, ForgeCommandRunner, ForgeFuture, ForgeKind, ForgeOperation,
    ForgeRemote, GitHubReviewRequestAdapter, GitLabReviewRequestAdapter, LinkStackInput,
    MergeReviewRequestInput, RealForgeCommandRunner, ReviewCommentSnapshot, ReviewRequestAttention,
    ReviewRequestError, ReviewRequestHead, ReviewRequestMergeOutcome, ReviewRequestMetadata,
    ReviewRequestSummary, StackLinkOutcome, StackUnavailable, UpdateReviewRequestInput,
    VerifiedHosts, detect_remote,
};

/// Async boundary used by app orchestration for forge review requests.
///
/// The app layer depends on this narrow contract so provider-specific request
/// formats remain isolated inside concrete adapters.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
pub trait ReviewRequestClient: Send + Sync {
    /// Detects whether `repo_url` belongs to one supported forge.
    ///
    /// # Errors
    /// Returns [`ReviewRequestError::UnsupportedRemote`] when the remote does
    /// not map to a supported forge.
    fn detect_remote(&self, repo_url: String) -> Result<ForgeRemote, ReviewRequestError>;

    /// Finds an existing review request for `source_branch`.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when the forge lookup
    /// cannot be completed.
    fn find_by_source_branch(
        &self,
        remote: ForgeRemote,
        source_branch: String,
    ) -> ForgeFuture<Result<Option<ReviewRequestSummary>, ReviewRequestError>>;

    /// Lists the review requests whose head is `source_branch` of the
    /// remote's own repository, so a fork's branch of the same name never
    /// matches, in any state, newest first: at most the 30 created last. A
    /// forge that filters by branch name only and cannot tell the
    /// repository's own from forks' within one page answers an error, never
    /// a short or empty list.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when authentication
    /// or the lookup fails or its answer cannot be read.
    fn find_all_by_source_branch(
        &self,
        remote: ForgeRemote,
        source_branch: String,
    ) -> ForgeFuture<Result<Vec<ReviewRequestHead>, ReviewRequestError>>;

    /// Reads one review request of the remote's own repository by provider
    /// display id, in any state.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when authentication
    /// or the read fails or its answer cannot be read, names another review
    /// request, or comes from another repository.
    fn review_request_head(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestHead, ReviewRequestError>>;

    /// Creates a new review request from `input`.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when creation fails.
    fn create_review_request(
        &self,
        remote: ForgeRemote,
        input: CreateReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>>;

    /// Refreshes one existing review request by provider display id.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when refresh fails.
    fn refresh_review_request(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>>;

    /// Loads the current title and body of one existing review request.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when metadata lookup
    /// fails.
    fn review_request_metadata(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestMetadata, ReviewRequestError>>;

    /// Best-effort syncs reconciled metadata after rechecking that the remote
    /// fields match the values used during evaluation.
    ///
    /// The provider CLI update is not atomic with the recheck, so a later
    /// concurrent manual edit can still be overwritten.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when metadata lookup,
    /// update, or refresh fails.
    fn sync_review_request_metadata(
        &self,
        remote: ForgeRemote,
        display_id: String,
        input: UpdateReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>>;

    /// Merges one open review request whose latest refresh reported the
    /// readiness `input.mode` names, or adds it to its target branch's merge
    /// queue.
    ///
    /// The forge state is read again first, and the merge is refused unless
    /// it still allows `input.mode`: open, not queued, at
    /// `input.expected_head_commit` when one is given, and ready (or ready
    /// with bypass) by the same rules a refresh reports. A draft is marked
    /// ready for review before it merges. GitLab merge requests are always
    /// refused.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when a forge command
    /// fails. A draft marked ready for review before the failure stays ready
    /// for review, and the error says so.
    fn merge_review_request(
        &self,
        remote: ForgeRemote,
        input: MergeReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestMergeOutcome, ReviewRequestError>>;

    /// Marks one draft review request ready for review, the same way
    /// [`merge_review_request`](Self::merge_review_request) marks a draft
    /// before it merges.
    ///
    /// # Errors
    /// Returns [`ReviewRequestError::OperationFailed`] before any command
    /// runs when `display_id` is malformed, and a provider-specific error
    /// when authentication or the change fails, or when a GitLab merge
    /// request is still a draft afterwards.
    fn mark_ready_for_review(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>>;

    /// Makes `target_branch` the branch one review request merges into.
    ///
    /// # Errors
    /// Returns [`ReviewRequestError::OperationFailed`] before any command
    /// runs when `display_id` is malformed, `target_branch` is not a valid
    /// branch name (blank, or starting with `-`, for example), and a
    /// provider-specific error when authentication or the change fails.
    fn retarget_review_request(
        &self,
        remote: ForgeRemote,
        display_id: String,
        target_branch: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>>;

    /// Returns the browser-openable URL for one review request.
    ///
    /// # Errors
    /// Returns [`ReviewRequestError::OperationFailed`] when the summary does
    /// not carry a web URL.
    fn review_request_web_url(
        &self,
        review_request: &ReviewRequestSummary,
    ) -> Result<String, ReviewRequestError>;

    /// Fetches the review-comment snapshot for one open review request.
    ///
    /// Returns both inline threads and review-request-wide comments. Threads
    /// are grouped by `path` and sorted by `(path, line)` by callers; adapters
    /// return what the forge reports without enforcing an ordering.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when the snapshot fetch
    /// cannot be completed (including authentication and host failures).
    fn fetch_review_comment_snapshot(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewCommentSnapshot, ReviewRequestError>>;

    /// Fetches the check and conflict facts of one open review request: its
    /// head commit, failed and pending checks for that commit, and merge
    /// conflicts with its target branch. `review_threads` is always empty.
    ///
    /// No thread, comment, or author is read, so the number of forge commands
    /// stays the same however many people commented. On GitLab, a head
    /// pipeline of another commit reports nothing unless it is a merged
    /// results or merge train pipeline, whose commit GitLab builds from the
    /// merge request, and `canceling` counts as pending.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when any forge lookup
    /// cannot be completed, so callers never act on partial facts.
    fn fetch_review_request_checks(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestAttention, ReviewRequestError>>;

    /// Fetches the conditions on one open review request that may need
    /// follow-up work: failed and pending checks for its head commit, merge
    /// conflicts with its target branch, and unresolved review threads
    /// awaiting a response from trusted authors.
    ///
    /// Checks are read as
    /// [`fetch_review_request_checks`](Self::fetch_review_request_checks)
    /// reads them, less the failed checks of trusted bots on GitHub.
    ///
    /// `trusted_bots` lists review-bot logins whose comments count as
    /// trusted and whose own failed checks are left to their review threads.
    /// GitHub matches bot accounts by login, never users with the same name;
    /// GitLab matches note author usernames.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when any forge lookup
    /// cannot be completed, including the author-trust lookups, so callers
    /// never act on partial facts.
    fn fetch_review_request_attention(
        &self,
        remote: ForgeRemote,
        display_id: String,
        trusted_bots: Vec<String>,
    ) -> ForgeFuture<Result<ReviewRequestAttention, ReviewRequestError>>;

    /// Reruns the failed jobs of each workflow run or pipeline named by
    /// `rerun_ids`, taken from
    /// [`ReviewCheckFailure::rerun_id`](crate::ReviewCheckFailure::rerun_id).
    ///
    /// Each distinct id is rerun once, in order, so several failed checks
    /// from one workflow run or pipeline request one rerun.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when an id is
    /// malformed or the forge rejects a rerun. Reruns requested before the
    /// failing one are not reverted.
    fn rerun_failed_checks(
        &self,
        remote: ForgeRemote,
        rerun_ids: Vec<String>,
    ) -> ForgeFuture<Result<(), ReviewRequestError>>;

    /// Adds one reply to an existing review thread.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when the reply cannot
    /// be posted.
    fn reply_to_thread(
        &self,
        remote: ForgeRemote,
        display_id: String,
        thread_id: String,
        body: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>>;

    /// Marks one existing review thread resolved.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when the thread cannot
    /// be resolved.
    fn resolve_thread(
        &self,
        remote: ForgeRemote,
        display_id: String,
        thread_id: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>>;

    /// Links review requests into one forge stack, bottom to top, so the
    /// forge shows them as one chain.
    ///
    /// On `GitHub` this runs `gh stack link` from the optional `gh stack`
    /// extension (`github/gh-stack`) with pull-request URLs only; without the
    /// extension it answers [`StackUnavailable::ExtensionMissing`]. A forge
    /// without stacks answers [`StackUnavailable::ForgeNotSupported`] before
    /// authentication and runs no command. Every failure of the link itself
    /// is a [`StackLinkOutcome::Unavailable`], so linking never fails a
    /// publish.
    ///
    /// # Errors
    /// Returns [`ReviewRequestError::OperationFailed`] before any command
    /// runs when `input` names fewer than two review requests, its base is
    /// not a valid branch name, or a display id is malformed, and a
    /// provider-specific error when authentication fails.
    fn link_stack(
        &self,
        remote: ForgeRemote,
        input: LinkStackInput,
    ) -> ForgeFuture<Result<StackLinkOutcome, ReviewRequestError>>;
}

/// Production [`ReviewRequestClient`] that routes to forge-specific adapters.
pub struct RealReviewRequestClient {
    command_runner: Arc<dyn ForgeCommandRunner>,
    /// The `GitLab` hosts whose versions a node call already checked.
    verified_hosts: VerifiedHosts,
}

impl RealReviewRequestClient {
    /// Builds the production client, which runs every forge CLI command in a
    /// new empty directory under `scratch_root`.
    ///
    /// The host keeps `scratch_root` where agents cannot write; the client
    /// creates it readable by its owner alone and refuses one that is a link
    /// or open to other users, since an agent that could swap a command's
    /// directory could run the forge CLI inside its own worktree.
    #[must_use]
    pub fn in_scratch_root(scratch_root: PathBuf) -> Self {
        Self::new(Arc::new(RealForgeCommandRunner::new(scratch_root)))
    }

    /// Builds one review-request client from a forge command runner.
    pub(crate) fn new(command_runner: Arc<dyn ForgeCommandRunner>) -> Self {
        Self {
            command_runner,
            verified_hosts: VerifiedHosts::default(),
        }
    }

    /// Runs `call` on an authenticated adapter selected for `remote`.
    ///
    /// `operation` names the public method in the execution context so its
    /// `forge.command` spans are attributable. Beneath an active trace, the
    /// authentication check that precedes every call records
    /// `forge.auth_check`.
    fn call_with_authenticated_adapter<T>(
        &self,
        remote: ForgeRemote,
        operation: &'static str,
        call: impl FnOnce(
            Arc<dyn ReviewRequestAdapter>,
            ForgeRemote,
        ) -> ForgeFuture<Result<T, ReviewRequestError>>
        + Send
        + 'static,
    ) -> ForgeFuture<Result<T, ReviewRequestError>>
    where
        T: Send + 'static,
    {
        self.call_checked(remote, operation, false, call)
    }

    /// Runs `call` like
    /// [`call_with_authenticated_adapter`](Self::call_with_authenticated_adapter)
    /// for a graph node, after the adapter found the forge's versions
    /// supported for `remote`'s host.
    fn call_node_with_authenticated_adapter<T>(
        &self,
        remote: ForgeRemote,
        operation: &'static str,
        call: impl FnOnce(
            Arc<dyn ReviewRequestAdapter>,
            ForgeRemote,
        ) -> ForgeFuture<Result<T, ReviewRequestError>>
        + Send
        + 'static,
    ) -> ForgeFuture<Result<T, ReviewRequestError>>
    where
        T: Send + 'static,
    {
        self.call_checked(remote, operation, true, call)
    }

    /// Authenticates, then checks versions when `is_node_call`, then runs
    /// `call`.
    fn call_checked<T>(
        &self,
        remote: ForgeRemote,
        operation: &'static str,
        is_node_call: bool,
        call: impl FnOnce(
            Arc<dyn ReviewRequestAdapter>,
            ForgeRemote,
        ) -> ForgeFuture<Result<T, ReviewRequestError>>
        + Send
        + 'static,
    ) -> ForgeFuture<Result<T, ReviewRequestError>>
    where
        T: Send + 'static,
    {
        let adapter = self.adapter_for(remote.forge_kind);

        Box::pin(async move {
            let context = Context::current().with_value(ForgeOperation(operation));

            async move {
                Self::check_authentication(adapter.ensure_authenticated(&remote), &remote).await?;
                if is_node_call {
                    adapter.ensure_node_versions(&remote).await?;
                }

                call(adapter, remote).await
            }
            .with_context(context)
            .await
        })
    }

    /// Builds one `GitLab` adapter that shares this client's checked hosts.
    fn gitlab_adapter(&self) -> GitLabReviewRequestAdapter {
        GitLabReviewRequestAdapter::new(Arc::clone(&self.command_runner))
            .with_verified_hosts(self.verified_hosts.clone())
    }

    /// Awaits one adapter authentication check, inside a `forge.auth_check`
    /// span when the current context is traced.
    async fn check_authentication(
        check: ForgeFuture<Result<(), ReviewRequestError>>,
        remote: &ForgeRemote,
    ) -> Result<(), ReviewRequestError> {
        if !Context::current().has_active_span() {
            return check.await;
        }

        let span = Span::child("forge.auth_check");
        span.attribute("agentty.forge.kind", remote.forge_kind.as_str());

        span.run(check, |_| Outcome::Failed).await
    }

    /// Returns one adapter implementation for `forge_kind`.
    fn adapter_for(&self, forge_kind: ForgeKind) -> Arc<dyn ReviewRequestAdapter> {
        match forge_kind {
            ForgeKind::GitHub => Arc::new(GitHubReviewRequestAdapter::new(Arc::clone(
                &self.command_runner,
            ))),
            ForgeKind::GitLab => Arc::new(self.gitlab_adapter()),
        }
    }
}

impl ReviewRequestClient for RealReviewRequestClient {
    fn detect_remote(&self, repo_url: String) -> Result<ForgeRemote, ReviewRequestError> {
        detect_remote(&repo_url)
    }

    fn find_by_source_branch(
        &self,
        remote: ForgeRemote,
        source_branch: String,
    ) -> ForgeFuture<Result<Option<ReviewRequestSummary>, ReviewRequestError>> {
        self.call_with_authenticated_adapter(
            remote,
            "find_by_source_branch",
            move |adapter, remote| {
                adapter.find_authenticated_by_source_branch(remote, source_branch)
            },
        )
    }

    fn find_all_by_source_branch(
        &self,
        remote: ForgeRemote,
        source_branch: String,
    ) -> ForgeFuture<Result<Vec<ReviewRequestHead>, ReviewRequestError>> {
        self.call_node_with_authenticated_adapter(
            remote,
            "find_all_by_source_branch",
            move |adapter, remote| {
                adapter.find_all_authenticated_by_source_branch(remote, source_branch)
            },
        )
    }

    fn review_request_head(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestHead, ReviewRequestError>> {
        self.call_node_with_authenticated_adapter(
            remote,
            "review_request_head",
            move |adapter, remote| adapter.authenticated_review_request_head(remote, display_id),
        )
    }

    fn create_review_request(
        &self,
        remote: ForgeRemote,
        input: CreateReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>> {
        let is_node_call = input.for_graph_node;

        self.call_checked(
            remote,
            "create_review_request",
            is_node_call,
            move |adapter, remote| adapter.create_authenticated_review_request(remote, input),
        )
    }

    fn refresh_review_request(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>> {
        self.call_with_authenticated_adapter(
            remote,
            "refresh_review_request",
            move |adapter, remote| adapter.refresh_authenticated_review_request(remote, display_id),
        )
    }

    fn review_request_metadata(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestMetadata, ReviewRequestError>> {
        self.call_with_authenticated_adapter(
            remote,
            "review_request_metadata",
            move |adapter, remote| {
                adapter.authenticated_review_request_metadata(remote, display_id)
            },
        )
    }

    fn sync_review_request_metadata(
        &self,
        remote: ForgeRemote,
        display_id: String,
        input: UpdateReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>> {
        self.call_with_authenticated_adapter(
            remote,
            "sync_review_request_metadata",
            move |adapter, remote| {
                adapter.sync_authenticated_review_request_metadata(remote, display_id, input)
            },
        )
    }

    fn merge_review_request(
        &self,
        remote: ForgeRemote,
        input: MergeReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestMergeOutcome, ReviewRequestError>> {
        self.call_with_authenticated_adapter(
            remote,
            "merge_review_request",
            move |adapter, remote| adapter.merge_authenticated_review_request(remote, input),
        )
    }

    fn mark_ready_for_review(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        if remote.forge_kind == ForgeKind::GitLab {
            let merge_request_iid = match GitLabReviewRequestAdapter::parse_display_id(&display_id)
            {
                Ok(merge_request_iid) => merge_request_iid,
                Err(error) => return Box::pin(async { Err(error) }),
            };
            let gitlab = GitLabReviewRequestAdapter::new(Arc::clone(&self.command_runner));

            return self.call_node_with_authenticated_adapter(
                remote,
                "mark_ready_for_review",
                move |_, remote| {
                    gitlab.mark_authenticated_ready_for_review(remote, merge_request_iid)
                },
            );
        }

        let pull_request_number = match GitHubReviewRequestAdapter::parse_display_id(&display_id) {
            Ok(pull_request_number) => pull_request_number,
            Err(error) => return Box::pin(async { Err(error) }),
        };
        let github = GitHubReviewRequestAdapter::new(Arc::clone(&self.command_runner));

        self.call_node_with_authenticated_adapter(
            remote,
            "mark_ready_for_review",
            move |_, remote| {
                github.mark_authenticated_ready_for_review(remote, pull_request_number)
            },
        )
    }

    fn retarget_review_request(
        &self,
        remote: ForgeRemote,
        display_id: String,
        target_branch: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        if remote.forge_kind == ForgeKind::GitLab {
            let command = match GitLabReviewRequestAdapter::retarget_command(
                &remote,
                &display_id,
                &target_branch,
            ) {
                Ok(command) => command,
                Err(error) => return Box::pin(async { Err(error) }),
            };
            let gitlab = GitLabReviewRequestAdapter::new(Arc::clone(&self.command_runner));

            return self.call_node_with_authenticated_adapter(
                remote,
                "retarget_review_request",
                move |_, remote| gitlab.retarget_authenticated_review_request(remote, command),
            );
        }

        let command = match GitHubReviewRequestAdapter::retarget_command(
            &remote,
            &display_id,
            &target_branch,
        ) {
            Ok(command) => command,
            Err(error) => return Box::pin(async { Err(error) }),
        };
        let github = GitHubReviewRequestAdapter::new(Arc::clone(&self.command_runner));

        self.call_node_with_authenticated_adapter(
            remote,
            "retarget_review_request",
            move |_, remote| github.retarget_authenticated_review_request(remote, command),
        )
    }

    fn review_request_web_url(
        &self,
        review_request: &ReviewRequestSummary,
    ) -> Result<String, ReviewRequestError> {
        if review_request.web_url.trim().is_empty() {
            return Err(ReviewRequestError::OperationFailed {
                forge_kind: review_request.forge_kind,
                message: "review request summary is missing a web URL".to_string(),
            });
        }

        Ok(review_request.web_url.clone())
    }

    fn fetch_review_comment_snapshot(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewCommentSnapshot, ReviewRequestError>> {
        self.call_with_authenticated_adapter(
            remote,
            "fetch_review_comment_snapshot",
            move |adapter, remote| {
                adapter.fetch_authenticated_review_comment_snapshot(remote, display_id)
            },
        )
    }

    fn fetch_review_request_checks(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestAttention, ReviewRequestError>> {
        self.call_node_with_authenticated_adapter(
            remote,
            "fetch_review_request_checks",
            move |adapter, remote| {
                adapter.fetch_authenticated_review_request_checks(remote, display_id)
            },
        )
    }

    fn fetch_review_request_attention(
        &self,
        remote: ForgeRemote,
        display_id: String,
        trusted_bots: Vec<String>,
    ) -> ForgeFuture<Result<ReviewRequestAttention, ReviewRequestError>> {
        self.call_with_authenticated_adapter(
            remote,
            "fetch_review_request_attention",
            move |adapter, remote| {
                adapter.fetch_authenticated_review_request_attention(
                    remote,
                    display_id,
                    trusted_bots,
                )
            },
        )
    }

    fn rerun_failed_checks(
        &self,
        remote: ForgeRemote,
        rerun_ids: Vec<String>,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        let mut distinct_rerun_ids = Vec::with_capacity(rerun_ids.len());
        for rerun_id in rerun_ids {
            if !distinct_rerun_ids.contains(&rerun_id) {
                distinct_rerun_ids.push(rerun_id);
            }
        }

        self.call_with_authenticated_adapter(
            remote,
            "rerun_failed_checks",
            move |adapter, remote| {
                adapter.rerun_authenticated_failed_checks(remote, distinct_rerun_ids)
            },
        )
    }

    fn reply_to_thread(
        &self,
        remote: ForgeRemote,
        display_id: String,
        thread_id: String,
        body: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        self.call_with_authenticated_adapter(remote, "reply_to_thread", move |adapter, remote| {
            adapter.reply_to_authenticated_thread(remote, display_id, thread_id, body)
        })
    }

    fn resolve_thread(
        &self,
        remote: ForgeRemote,
        display_id: String,
        thread_id: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        self.call_with_authenticated_adapter(remote, "resolve_thread", move |adapter, remote| {
            adapter.resolve_authenticated_thread(remote, display_id, thread_id)
        })
    }

    fn link_stack(
        &self,
        remote: ForgeRemote,
        input: LinkStackInput,
    ) -> ForgeFuture<Result<StackLinkOutcome, ReviewRequestError>> {
        if remote.forge_kind == ForgeKind::GitLab {
            return Box::pin(async {
                Ok(StackLinkOutcome::Unavailable(
                    StackUnavailable::ForgeNotSupported,
                ))
            });
        }

        let command = match GitHubReviewRequestAdapter::link_stack_command(&remote, &input) {
            Ok(command) => command,
            Err(error) => return Box::pin(async { Err(error) }),
        };
        let github = GitHubReviewRequestAdapter::new(Arc::clone(&self.command_runner));

        self.call_with_authenticated_adapter(remote, "link_stack", move |_, remote| {
            github.link_authenticated_stack(remote, command)
        })
    }
}

/// Provider-specific operation boundary used after client-level authentication.
///
/// The production client selects one implementation, calls
/// [`ReviewRequestAdapter::ensure_authenticated`] once, and then invokes the
/// requested operation without provider-specific dispatch in each public
/// method.
pub(crate) trait ReviewRequestAdapter: Send + Sync {
    /// Verifies that CLI authentication succeeds for `remote`.
    ///
    /// # Errors
    /// Returns a provider-specific review-request error when the forge CLI is
    /// unavailable, unauthenticated, or cannot resolve the target host.
    fn ensure_authenticated(
        &self,
        remote: &ForgeRemote,
    ) -> ForgeFuture<Result<(), ReviewRequestError>>;

    /// Refuses a graph node's call when the forge's server or CLI is older
    /// than the versions node calls were checked against, or reports a
    /// version that cannot be read. Runs once per host per process after
    /// authentication; a forge with no such check accepts every version.
    fn ensure_node_versions(
        &self,
        _remote: &ForgeRemote,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        Box::pin(async { Ok(()) })
    }

    /// Finds one review request after the production client has authenticated.
    fn find_authenticated_by_source_branch(
        &self,
        remote: ForgeRemote,
        source_branch: String,
    ) -> ForgeFuture<Result<Option<ReviewRequestSummary>, ReviewRequestError>>;

    /// Lists a branch's review requests in any state after authentication.
    fn find_all_authenticated_by_source_branch(
        &self,
        remote: ForgeRemote,
        source_branch: String,
    ) -> ForgeFuture<Result<Vec<ReviewRequestHead>, ReviewRequestError>>;

    /// Reads one review request in any state after authentication.
    fn authenticated_review_request_head(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestHead, ReviewRequestError>>;

    /// Creates one review request after the production client has
    /// authenticated.
    fn create_authenticated_review_request(
        &self,
        remote: ForgeRemote,
        input: CreateReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>>;

    /// Refreshes one existing review request after authentication.
    fn refresh_authenticated_review_request(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>>;

    /// Loads current review-request metadata after authentication.
    fn authenticated_review_request_metadata(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestMetadata, ReviewRequestError>>;

    /// Synchronizes review-request metadata after authentication.
    fn sync_authenticated_review_request_metadata(
        &self,
        remote: ForgeRemote,
        display_id: String,
        input: UpdateReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>>;

    /// Merges or queues one review request after authentication.
    fn merge_authenticated_review_request(
        &self,
        remote: ForgeRemote,
        input: MergeReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestMergeOutcome, ReviewRequestError>>;

    /// Fetches a review-comment snapshot after authentication.
    fn fetch_authenticated_review_comment_snapshot(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewCommentSnapshot, ReviewRequestError>>;

    /// Fetches review-request check facts after authentication, with empty
    /// review threads.
    fn fetch_authenticated_review_request_checks(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestAttention, ReviewRequestError>>;

    /// Fetches review-request attention facts after authentication, trusting
    /// the review bots named by `trusted_bots`.
    fn fetch_authenticated_review_request_attention(
        &self,
        remote: ForgeRemote,
        display_id: String,
        trusted_bots: Vec<String>,
    ) -> ForgeFuture<Result<ReviewRequestAttention, ReviewRequestError>>;

    /// Reruns the failed jobs of each distinct workflow run or pipeline in
    /// `rerun_ids` after authentication.
    fn rerun_authenticated_failed_checks(
        &self,
        remote: ForgeRemote,
        rerun_ids: Vec<String>,
    ) -> ForgeFuture<Result<(), ReviewRequestError>>;

    /// Adds one reply after authentication.
    fn reply_to_authenticated_thread(
        &self,
        remote: ForgeRemote,
        display_id: String,
        thread_id: String,
        body: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>>;

    /// Resolves one review thread after authentication.
    fn resolve_authenticated_thread(
        &self,
        remote: ForgeRemote,
        display_id: String,
        thread_id: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>>;
}

#[cfg(test)]
#[path = "client_test.rs"]
mod tests;
