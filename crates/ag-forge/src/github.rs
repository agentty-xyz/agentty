//! GitHub review-request adapter routed through the `gh` CLI.

use std::sync::Arc;

use serde::Deserialize;

use super::{
    CreateReviewRequestInput, ForgeCommand, ForgeCommandRunner, ForgeFuture, ForgeKind,
    ForgeRemote, MergeReviewRequestInput, ReviewCheckFailure, ReviewCheckHold,
    ReviewCheckHoldReason, ReviewComment, ReviewCommentAnchorSide, ReviewCommentSnapshot,
    ReviewCommentThread, ReviewRequestAdapter, ReviewRequestAttention, ReviewRequestError,
    ReviewRequestHead, ReviewRequestMergeMode, ReviewRequestMergeOutcome, ReviewRequestMetadata,
    ReviewRequestMetadataEdit, ReviewRequestOperations, ReviewRequestState, ReviewRequestSummary,
    SyncReviewRequestMetadataConfig, UpdateReviewRequestInput, is_branch_name, is_full_object_id,
    is_github_host, map_parse_error, normalize_provider_label, operation_failed, parse_remote_url,
    status_summary_parts, strip_port,
};

#[path = "github_review_target.rs"]
mod review_target;
#[path = "github_stack.rs"]
mod stack;

/// Length of the abbreviated commit hashes shown in merge refusals.
const SHORT_COMMIT_LENGTH: usize = 7;

/// Pull-request fields every readiness evaluation reads, shared by the
/// refresh query and the query that rechecks readiness before a merge.
macro_rules! pull_request_status_fields {
    () => {
        "number title state url baseRefName headRefName isDraft isInMergeQueue mergeable \
         mergeStateStatus reviewDecision mergedAt statusCheckRollup { state contexts(first: 100) { \
         nodes { ... on CheckRun { name } ... on StatusContext { context } } pageInfo { \
         hasNextPage } } } reviewThreads(first: 100) { totalCount nodes { isResolved } } baseRef { \
         refUpdateRule { requiredStatusCheckContexts } rules(first: 100) { totalCount nodes { \
         parameters { ... on RequiredStatusChecksParameters { requiredStatusChecks { context } } } \
         } } } viewerCanMergeAsAdmin"
    };
}

/// One compact status query replaces `gh pr view` during each review refresh.
///
/// The rollup check names and the base branch's required status checks let
/// bypass readiness wait for required checks that have not reported yet.
/// `isInMergeQueue` reports whether the pull request waits in its base
/// branch's merge queue.
const PULL_REQUEST_STATUS_QUERY: &str = concat!(
    "query($owner: String!, $repo: String!, $number: Int!) { repository(owner: $owner, name: \
     $repo) { pullRequest(number: $number) { ",
    pull_request_status_fields!(),
    " } } }"
);

/// Status query read immediately before a merge: the refresh fields plus the
/// head commit the merge must match, whether the base branch requires a
/// merge queue, whether auto-merge is already enabled, and the merge methods
/// the repository allows.
const PULL_REQUEST_MERGE_CANDIDATE_QUERY: &str = concat!(
    "query($owner: String!, $repo: String!, $number: Int!) { repository(owner: $owner, name: \
     $repo) { mergeCommitAllowed rebaseMergeAllowed squashMergeAllowed pullRequest(number: \
     $number) { ",
    pull_request_status_fields!(),
    " headRefOid isMergeQueueEnabled autoMergeRequest { enabledAt } } } }"
);

/// Query read after `gh pr merge` succeeds, telling a merge from a queued
/// pull request.
const PULL_REQUEST_MERGE_RESULT_QUERY: &str =
    "query($owner: String!, $repo: String!, $number: Int!) { repository(owner: $owner, name: \
     $repo) { pullRequest(number: $number) { state mergedAt mergeCommit { oid } isInMergeQueue \
     autoMergeRequest { enabledAt } } } }";

/// Paginated GraphQL query used when a required check may be reported beyond
/// the first page of rollup contexts.
///
/// Each page carries the current rollup state so readiness never pairs newly
/// fetched check names with an earlier success.
const STATUS_CONTEXTS_QUERY: &str =
    "query($owner: String!, $repo: String!, $number: Int!, $endCursor: String) { \
     repository(owner: $owner, name: $repo) { pullRequest(number: $number) { statusCheckRollup { \
     state contexts(first: 100, after: $endCursor) { nodes { ... on CheckRun { name } ... on \
     StatusContext { context } } pageInfo { hasNextPage endCursor } } } } } }";

/// Paginated query for the head commit, mergeability, and check outcomes that
/// may need follow-up work.
///
/// Each page carries the head commit so check outcomes are never combined
/// across a push that landed during pagination.
const PULL_REQUEST_ATTENTION_QUERY: &str =
    "query($owner: String!, $repo: String!, $number: Int!, $endCursor: String) { \
     repository(owner: $owner, name: $repo) { pullRequest(number: $number) { headRefOid mergeable \
     statusCheckRollup { contexts(first: 100, after: $endCursor) { nodes { __typename ... on \
     CheckRun { name status conclusion detailsUrl checkSuite { app { slug } } } ... on \
     StatusContext { context state targetUrl } } pageInfo { hasNextPage endCursor } } } } } }";

/// Slug of the GitHub App that reports GitHub Actions check runs.
const GITHUB_ACTIONS_APP_SLUG: &str = "github-actions";

/// Path segment that precedes the workflow run id in a GitHub Actions check
/// run's details URL, such as `.../actions/runs/{id}/job/{job_id}`.
const WORKFLOW_RUN_URL_SEGMENT: &str = "/actions/runs/";

/// Paginated GraphQL query used to fetch review threads for one pull request.
const REVIEW_THREADS_QUERY: &str =
    "query($owner: String!, $repo: String!, $number: Int!, $endCursor: String) { \
     repository(owner: $owner, name: $repo) { pullRequest(number: $number) { reviewThreads(first: \
     100, after: $endCursor) { nodes { id diffSide isOutdated isResolved line path startLine \
     subjectType comments(first: 100) { nodes { author { __typename login } authorAssociation \
     body viewerDidAuthor } pageInfo { hasNextPage endCursor } } } pageInfo { hasNextPage \
     endCursor } } } } }";
/// Paginated GraphQL query used to fetch pull-request conversation comments.
const PULL_REQUEST_COMMENTS_QUERY: &str =
    "query($owner: String!, $repo: String!, $number: Int!, $endCursor: String) { \
     repository(owner: $owner, name: $repo) { pullRequest(number: $number) { comments(first: 100, \
     after: $endCursor) { nodes { author { login } body viewerDidAuthor } pageInfo { hasNextPage \
     endCursor } } } } }";
/// Paginated GraphQL query used when one review thread exceeds 100 comments.
const THREAD_COMMENTS_QUERY: &str = "query($threadId: ID!, $endCursor: String) { node(id: \
                                     $threadId) { ... on PullRequestReviewThread { \
                                     comments(first: 100, after: $endCursor) { nodes { author { \
                                     __typename login } authorAssociation body viewerDidAuthor } \
                                     pageInfo { hasNextPage endCursor } } } } }";
/// GraphQL mutation used to add one reply to a pull-request review thread.
const REPLY_TO_THREAD_MUTATION: &str =
    "mutation($threadId: ID!, $body: String!) { addPullRequestReviewThreadReply(input: { \
     pullRequestReviewThreadId: $threadId, body: $body }) { comment { id } } }";
/// GraphQL mutation used to resolve one pull-request review thread.
const RESOLVE_THREAD_MUTATION: &str = "mutation($threadId: ID!) { resolveReviewThread(input: { \
                                       threadId: $threadId }) { thread { id isResolved } } }";

/// GitHub pull-request adapter that normalizes `gh` command output.
#[derive(Clone)]
pub(crate) struct GitHubReviewRequestAdapter {
    operations: ReviewRequestOperations,
}

impl GitHubReviewRequestAdapter {
    /// Builds one GitHub adapter from a forge command runner.
    pub(crate) fn new(command_runner: Arc<dyn ForgeCommandRunner>) -> Self {
        Self {
            operations: ReviewRequestOperations::new(command_runner),
        }
    }

    /// Returns normalized GitHub remote metadata when `repo_url` is supported.
    pub(crate) fn detect_remote(repo_url: &str) -> Option<ForgeRemote> {
        let parsed_remote = parse_remote_url(repo_url)?;
        if !is_github_host(strip_port(&parsed_remote.host)) {
            return None;
        }

        Some(parsed_remote.into_forge_remote(ForgeKind::GitHub))
    }

    /// Builds the `gh auth status` command for one GitHub host.
    ///
    /// Seen with `gh` 2.105 on 2026-12-03: the command needs the network, since
    /// it calls the API, one `GET https://api.github.com/` per account, as
    /// `GH_DEBUG=api gh auth status` shows.
    fn auth_status_command(remote: &ForgeRemote) -> ForgeCommand {
        Self::github_command(
            remote,
            vec![
                "auth".to_string(),
                "status".to_string(),
                "--hostname".to_string(),
                Self::host(remote).to_string(),
            ],
        )
    }

    /// Builds one base `gh` command with deterministic color settings and
    /// the remote's host.
    ///
    /// Every caller names the repository itself, by `--repo`, an API path,
    /// or `GH_REPO`, and the host with it, so the command needs no
    /// repository around it: the runner starts it in a neutral directory.
    /// `GH_HOST` names the host too, as `GITLAB_HOST` does for `glab`, so a
    /// `GH_HOST` the user's shell exports never sends a call elsewhere.
    fn github_command(remote: &ForgeRemote, arguments: Vec<String>) -> ForgeCommand {
        ForgeCommand::new("gh", arguments)
            .with_environment("CLICOLOR", "0")
            .with_environment("NO_COLOR", "1")
            .with_environment("GH_HOST", Self::host(remote).to_string())
    }

    /// Returns the host `gh` is given for `remote`: the hostname without a
    /// web port, which `gh` reads as another host (`github.com:443`) or
    /// rejects as a hostname.
    fn host(remote: &ForgeRemote) -> &str {
        strip_port(&remote.host)
    }

    /// Returns `remote`'s repository as `HOST/OWNER/REPO`, which `gh` takes
    /// in `--repo` and `GH_REPO`. A bare `OWNER/REPO` would follow the
    /// `GH_HOST` of the caller's environment.
    fn repository(remote: &ForgeRemote) -> String {
        format!("{}/{}", Self::host(remote), remote.project_path())
    }

    /// Builds the `gh api` lookup command for open pull requests matching
    /// `source_branch`.
    fn lookup_command(remote: &ForgeRemote, source_branch: &str) -> ForgeCommand {
        Self::branch_pulls_command(remote, source_branch, "open", 1)
    }

    /// Builds the `gh api` command listing the 30 pull requests created last
    /// whose head is `source_branch` of the remote's owner, in any state.
    fn lookup_all_command(remote: &ForgeRemote, source_branch: &str) -> ForgeCommand {
        Self::branch_pulls_command(remote, source_branch, "all", 30)
    }

    /// Builds the `gh api` command listing up to `per_page` pull requests in
    /// `state` whose head is `owner:source_branch`, newest first. The owner
    /// keeps out another owner's fork; a fork under the same owner is left
    /// out by the parser, which compares the head's repository with the
    /// base's.
    fn branch_pulls_command(
        remote: &ForgeRemote,
        source_branch: &str,
        state: &str,
        per_page: u8,
    ) -> ForgeCommand {
        Self::github_command(
            remote,
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                Self::host(remote).to_string(),
                "--method".to_string(),
                "GET".to_string(),
                format!("repos/{}/{}/pulls", remote.namespace, remote.project),
                "-f".to_string(),
                format!("head={}:{}", remote.namespace, source_branch),
                "-f".to_string(),
                format!("state={state}"),
                "-f".to_string(),
                "sort=created".to_string(),
                "-f".to_string(),
                "direction=desc".to_string(),
                "-f".to_string(),
                format!("per_page={per_page}"),
            ],
        )
    }

    /// Builds the `gh api` command reading pull request `number`.
    fn head_command(remote: &ForgeRemote, number: &str) -> ForgeCommand {
        Self::github_command(
            remote,
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                Self::host(remote).to_string(),
                "--method".to_string(),
                "GET".to_string(),
                format!(
                    "repos/{}/{}/pulls/{number}",
                    remote.namespace, remote.project
                ),
            ],
        )
    }

    /// Parses a list of pull requests into the heads of those whose head is
    /// in the remote's own repository.
    fn parse_review_request_heads(
        stdout: &str,
        remote: &ForgeRemote,
    ) -> Result<Vec<ReviewRequestHead>, String> {
        let pull_requests: Vec<GitHubPullRequestHeadResponse> = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitHub pull-request list response: {error}"))?;

        pull_requests
            .into_iter()
            .filter(GitHubPullRequestHeadResponse::is_from_own_repository)
            .map(|pull_request| pull_request.into_head(remote))
            .collect()
    }

    /// Parses one pull request into its head, refusing an answer about
    /// another pull request than `number` or one whose head is in another
    /// repository.
    fn parse_review_request_head(
        stdout: &str,
        remote: &ForgeRemote,
        number: &str,
    ) -> Result<ReviewRequestHead, String> {
        let pull_request: GitHubPullRequestHeadResponse = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitHub pull-request response: {error}"))?;
        if pull_request.number.to_string() != number {
            return Err(format!(
                "GitHub answered for pull request #{} instead of #{number}",
                pull_request.number
            ));
        }
        if !pull_request.is_from_own_repository() {
            return Err(format!(
                "GitHub pull request #{number} comes from another repository"
            ));
        }

        pull_request.into_head(remote)
    }

    /// Parses one optional display id from a GitHub pull-request lookup
    /// response.
    fn parse_lookup_display_id(stdout: &str) -> Result<Option<String>, String> {
        let pull_requests: Vec<GitHubLookupResponse> = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitHub pull-request lookup response: {error}"))?;

        Ok(pull_requests
            .first()
            .map(|pull_request| format!("#{}", pull_request.number)))
    }

    /// Builds the `gh pr create` command for `input`.
    ///
    /// GitHub pull requests default to draft so session-published review
    /// requests do not appear ready for merge before the user chooses to
    /// mark them ready.
    fn create_command(remote: &ForgeRemote, input: &CreateReviewRequestInput) -> ForgeCommand {
        Self::github_command(
            remote,
            vec![
                "pr".to_string(),
                "create".to_string(),
                "--draft".to_string(),
                "--repo".to_string(),
                Self::repository(remote),
                "--head".to_string(),
                input.source_branch.clone(),
                "--base".to_string(),
                input.target_branch.clone(),
                "--title".to_string(),
                input.title.clone(),
                "--body".to_string(),
                input.body.clone().unwrap_or_default(),
            ],
        )
    }

    /// Parses one GitHub pull-request display id into the numeric argument for
    /// `gh`.
    pub(crate) fn parse_display_id(display_id: &str) -> Result<String, ReviewRequestError> {
        let trimmed = display_id.trim().trim_start_matches('#');
        if trimmed.is_empty() || !trimmed.chars().all(|character| character.is_ascii_digit()) {
            return Err(ReviewRequestError::OperationFailed {
                forge_kind: ForgeKind::GitHub,
                message: format!("invalid GitHub pull-request display id: `{display_id}`"),
            });
        }

        Ok(trimmed.to_string())
    }

    /// Builds one small GraphQL status request for a pull request.
    fn view_command(remote: &ForgeRemote, pull_request_number: &str) -> ForgeCommand {
        Self::pull_request_graphql_command(remote, PULL_REQUEST_STATUS_QUERY, pull_request_number)
    }

    /// Builds one single-page `gh api graphql` request scoped to a pull
    /// request.
    fn pull_request_graphql_command(
        remote: &ForgeRemote,
        query: &str,
        pull_request_number: &str,
    ) -> ForgeCommand {
        Self::github_command(
            remote,
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                Self::host(remote).to_string(),
                "graphql".to_string(),
                "-f".to_string(),
                format!("query={query}"),
                "-F".to_string(),
                format!("owner={}", remote.namespace),
                "-F".to_string(),
                format!("repo={}", remote.project),
                "-F".to_string(),
                format!("number={pull_request_number}"),
            ],
        )
    }

    /// Parses one pull-request status payload from the compact GraphQL
    /// response.
    fn parse_view_pull_request(stdout: &str) -> Result<GitHubViewResponse, String> {
        let response: GitHubViewEnvelope = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitHub pull-request view response: {error}"))?;

        response
            .data
            .and_then(|data| data.repository)
            .and_then(|repository| repository.pull_request)
            .ok_or_else(|| {
                "GitHub pull-request view response is missing a pull request".to_string()
            })
    }

    /// Builds one paginated GraphQL command for every rollup check run and
    /// commit status.
    fn status_contexts_command(remote: &ForgeRemote, pull_request_number: &str) -> ForgeCommand {
        Self::paginated_graphql_command(
            remote,
            STATUS_CONTEXTS_QUERY,
            vec![
                format!("owner={}", remote.namespace),
                format!("repo={}", remote.project),
                format!("number={pull_request_number}"),
            ],
        )
    }

    /// Parses and combines all `--slurp` pages of rollup contexts into one
    /// rollup.
    ///
    /// The combined state is `SUCCESS` only when every page reported
    /// `SUCCESS`; otherwise it keeps the first non-passing page state, so a
    /// check that started or failed during pagination withholds readiness.
    fn parse_status_check_rollup_pages(stdout: &str) -> Result<GitHubStatusCheckRollup, String> {
        let responses: Vec<GitHubStatusContextsEnvelope> = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitHub status-check contexts response: {error}"))?;
        let mut contexts = Vec::new();
        let mut state: Option<String> = None;
        for response in responses {
            let Some(rollup) = response
                .data
                .and_then(|data| data.repository)
                .and_then(|repository| repository.pull_request)
                .and_then(|pull_request| pull_request.status_check_rollup)
            else {
                return Err(
                    "GitHub status-check contexts response is missing a status check rollup"
                        .to_string(),
                );
            };

            if state.as_deref().is_none_or(|state| state == "SUCCESS") {
                state = Some(rollup.state);
            }
            contexts.extend(rollup.contexts.nodes);
        }
        let state = state
            .ok_or_else(|| "GitHub status-check contexts response contains no pages".to_string())?;

        Ok(GitHubStatusCheckRollup {
            contexts: Some(GitHubStatusContextConnection {
                nodes: contexts,
                page_info: None,
            }),
            state,
        })
    }

    /// Builds one paginated GraphQL command for head-commit, mergeability,
    /// and every check fact of one pull request.
    fn attention_command(remote: &ForgeRemote, pull_request_number: &str) -> ForgeCommand {
        Self::paginated_graphql_command(
            remote,
            PULL_REQUEST_ATTENTION_QUERY,
            vec![
                format!("owner={}", remote.namespace),
                format!("repo={}", remote.project),
                format!("number={pull_request_number}"),
            ],
        )
    }

    /// Runs the paginated attention query and combines its pages, with empty
    /// review threads; failed checks of apps in `trusted_bots` are left out.
    async fn fetch_attention_checks(
        operations: &ReviewRequestOperations,
        remote: &ForgeRemote,
        pull_request_number: &str,
        trusted_bots: &[String],
    ) -> Result<ReviewRequestAttention, ReviewRequestError> {
        let attention_output = operations
            .run_review_command(
                remote,
                Self::attention_command(remote, pull_request_number),
                "fetch pull-request attention",
            )
            .await?;

        map_parse_error(
            ForgeKind::GitHub,
            Self::parse_attention_pages(&attention_output.stdout, trusted_bots),
        )
    }

    /// Parses and combines all `--slurp` pages of head-commit, mergeability,
    /// and check facts from the attention query. Review threads are loaded
    /// separately.
    ///
    /// Every page must report the same head commit; otherwise the checks
    /// belong to different commits and the lookup fails instead of reporting
    /// mixed facts. Failed check runs reported by an app in `trusted_bots`
    /// are left to that bot's review threads; they still count as pending
    /// while they run, and as succeeded, held, or skipped once completed.
    fn parse_attention_pages(
        stdout: &str,
        trusted_bots: &[String],
    ) -> Result<ReviewRequestAttention, String> {
        let responses: Vec<GitHubAttentionEnvelope> = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitHub pull-request attention response: {error}"))?;
        let mut combined: Option<ReviewRequestAttention> = None;
        let mut check_count = 0_usize;
        let mut skipped_check_count = 0_usize;
        for response in responses {
            let pull_request = response
                .data
                .and_then(|data| data.repository)
                .and_then(|repository| repository.pull_request)
                .ok_or_else(|| {
                    "GitHub pull-request attention response is missing a pull request".to_string()
                })?;
            let attention = combined.get_or_insert_with(|| ReviewRequestAttention {
                head_commit: pull_request.head_ref_oid.clone(),
                ..ReviewRequestAttention::default()
            });
            if attention.head_commit != pull_request.head_ref_oid {
                return Err(
                    "GitHub pull-request head commit changed while its checks were loading"
                        .to_string(),
                );
            }

            attention.has_merge_conflict |=
                pull_request.mergeable.as_deref() == Some("CONFLICTING");
            let check_contexts = pull_request
                .status_check_rollup
                .into_iter()
                .flat_map(|rollup| rollup.contexts.nodes)
                .flatten();
            for check_context in check_contexts {
                check_count += 1;
                attention.has_pending_checks |= check_context.is_pending();
                if !check_context.is_reported_by(trusted_bots) {
                    attention.failed_checks.extend(check_context.failure());
                }
                match check_context.settled_outcome() {
                    Some(GitHubSettledCheck::Succeeded) => attention.succeeded_check_count += 1,
                    Some(GitHubSettledCheck::Skipped) => skipped_check_count += 1,
                    Some(GitHubSettledCheck::Held(hold)) => attention.held_checks.push(hold),
                    None => {}
                }
            }
        }

        let mut attention = combined.ok_or_else(|| {
            "GitHub pull-request attention response contains no pages".to_string()
        })?;
        attention.has_only_skipped_checks = check_count > 0 && skipped_check_count == check_count;

        Ok(attention)
    }

    /// Builds GitHub-specific metadata view and edit configuration.
    fn metadata_sync_config() -> SyncReviewRequestMetadataConfig {
        SyncReviewRequestMetadataConfig {
            edit_metadata_command: Self::edit_metadata_command,
            edit_operation: "update pull-request metadata",
            parse_display_id: Self::parse_display_id,
            parse_metadata_response: Self::parse_metadata_response,
            view_metadata_command: Self::view_metadata_command,
            view_operation: "view pull-request metadata",
        }
    }

    /// Builds the `gh pr edit` command for updating one pull-request
    /// title/body.
    fn edit_metadata_command(
        remote: &ForgeRemote,
        pull_request_number: &str,
        edit: &ReviewRequestMetadataEdit,
    ) -> ForgeCommand {
        let mut arguments = vec![
            "pr".to_string(),
            "edit".to_string(),
            pull_request_number.to_string(),
            "--repo".to_string(),
            Self::repository(remote),
        ];
        if let Some(title) = edit.title.as_ref() {
            arguments.extend(["--title".to_string(), title.clone()]);
        }
        if let Some(body) = edit.body.as_ref() {
            arguments.extend(["--body".to_string(), body.clone()]);
        }

        Self::github_command(remote, arguments)
    }

    /// Parses current pull-request title/body metadata from `gh pr view` JSON.
    fn parse_metadata_response(stdout: &str) -> Result<ReviewRequestMetadata, String> {
        let metadata: GitHubMetadataResponse = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitHub pull-request metadata response: {error}"))?;

        Ok(ReviewRequestMetadata {
            body: metadata.body,
            title: metadata.title,
        })
    }

    /// Builds the `gh pr view` command that reads title/body metadata used for
    /// change detection before editing a pull request.
    fn view_metadata_command(remote: &ForgeRemote, pull_request_number: &str) -> ForgeCommand {
        Self::github_command(
            remote,
            vec![
                "pr".to_string(),
                "view".to_string(),
                pull_request_number.to_string(),
                "--repo".to_string(),
                Self::repository(remote),
                "--json".to_string(),
                "title,body".to_string(),
            ],
        )
    }

    /// Builds one paginated `gh api graphql` command that fetches review
    /// threads.
    fn review_threads_command(remote: &ForgeRemote, pull_request_number: &str) -> ForgeCommand {
        Self::paginated_graphql_command(
            remote,
            REVIEW_THREADS_QUERY,
            vec![
                format!("owner={}", remote.namespace),
                format!("repo={}", remote.project),
                format!("number={pull_request_number}"),
            ],
        )
    }

    /// Builds one `gh api graphql --paginate --slurp` command.
    fn paginated_graphql_command(
        remote: &ForgeRemote,
        query: &str,
        variables: Vec<String>,
    ) -> ForgeCommand {
        let mut arguments = vec![
            "api".to_string(),
            "--hostname".to_string(),
            Self::host(remote).to_string(),
            "graphql".to_string(),
            "--paginate".to_string(),
            "--slurp".to_string(),
            "-f".to_string(),
            format!("query={query}"),
        ];
        for variable in variables {
            arguments.extend(["-F".to_string(), variable]);
        }

        Self::github_command(remote, arguments)
    }

    /// Parses and combines all `--slurp` pages from a review-threads query.
    fn parse_review_thread_pages(stdout: &str) -> Result<Vec<GitHubReviewThreadNode>, String> {
        let responses: Vec<GitHubReviewThreadsEnvelope> = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitHub review-threads response: {error}"))?;
        let mut thread_nodes = Vec::new();
        for response in responses {
            let Some(data) = response.data else {
                return Err("GitHub review-threads response is missing a data payload".to_string());
            };
            let Some(pull_request) = data
                .repository
                .and_then(|repository| repository.pull_request)
            else {
                return Err("GitHub review-threads response is missing a pull request".to_string());
            };

            thread_nodes.extend(pull_request.review_threads.nodes);
        }

        Ok(thread_nodes)
    }

    /// Builds one paginated GraphQL command for pull-request conversation
    /// comments.
    fn pull_request_comments_command(
        remote: &ForgeRemote,
        pull_request_number: &str,
    ) -> ForgeCommand {
        Self::paginated_graphql_command(
            remote,
            PULL_REQUEST_COMMENTS_QUERY,
            vec![
                format!("owner={}", remote.namespace),
                format!("repo={}", remote.project),
                format!("number={pull_request_number}"),
            ],
        )
    }

    /// Parses and combines all pull-request conversation-comment pages.
    fn parse_pull_request_comment_pages(stdout: &str) -> Result<Vec<ReviewComment>, String> {
        let responses: Vec<GitHubPullRequestCommentsEnvelope> = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitHub pull-request comments response: {error}"))?;
        let mut comments = Vec::new();
        for response in responses {
            let Some(data) = response.data else {
                return Err(
                    "GitHub pull-request comments response is missing a data payload".to_string(),
                );
            };
            let Some(pull_request) = data
                .repository
                .and_then(|repository| repository.pull_request)
            else {
                return Err(
                    "GitHub pull-request comments response is missing a pull request".to_string(),
                );
            };

            comments.extend(
                pull_request
                    .comments
                    .nodes
                    .into_iter()
                    .map(Self::review_comment_from_node),
            );
        }

        Ok(comments)
    }

    /// Converts one GraphQL comment node into the forge-neutral representation.
    fn review_comment_from_node(node: GitHubReviewCommentNode) -> ReviewComment {
        ReviewComment {
            author: node
                .author
                .map_or_else(|| "ghost".to_string(), |author| author.login),
            authored_by_current_user: node.viewer_did_author,
            body: node.body,
        }
    }

    /// Builds one paginated GraphQL command for all comments in one review
    /// thread.
    fn thread_comments_command(remote: &ForgeRemote, thread_id: &str) -> ForgeCommand {
        Self::paginated_graphql_command(
            remote,
            THREAD_COMMENTS_QUERY,
            vec![format!("threadId={thread_id}")],
        )
    }

    /// Parses and combines all comments pages for one oversized review thread.
    fn parse_thread_comment_pages(stdout: &str) -> Result<Vec<GitHubReviewCommentNode>, String> {
        let responses: Vec<GitHubThreadCommentsEnvelope> = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitHub review-thread comments response: {error}"))?;
        let mut comments = Vec::new();
        for response in responses {
            let Some(data) = response.data else {
                return Err(
                    "GitHub review-thread comments response is missing a data payload".to_string(),
                );
            };
            let Some(thread) = data.node else {
                return Err(
                    "GitHub review-thread comments response is missing a thread".to_string()
                );
            };

            comments.extend(thread.comments.nodes);
        }

        Ok(comments)
    }

    /// Converts one GraphQL thread node into the forge-neutral representation.
    fn review_comment_thread_from_node(node: GitHubReviewThreadNode) -> ReviewCommentThread {
        let line = if node.subject_type == "FILE" {
            None
        } else {
            node.line
        };
        ReviewCommentThread {
            anchor_side: Self::github_anchor_side(&node),
            comments: node
                .comments
                .nodes
                .into_iter()
                .map(Self::review_comment_from_node)
                .collect(),
            id: node.id,
            is_outdated: Some(node.is_outdated),
            is_resolved: node.is_resolved,
            line,
            path: node.path,
            start_line: node.start_line,
        }
    }

    /// Converts one thread awaiting a response from a trusted author, keeping
    /// only comments written by trusted authors.
    ///
    /// Untrusted comments are dropped before the thread is evaluated, so they
    /// can neither request work nor hide a trusted request. Returns `None`
    /// for resolved threads, threads without a trusted comment, and threads
    /// whose latest trusted comment is an Agentty reply.
    fn trusted_review_thread_from_node(
        node: GitHubReviewThreadNode,
        trusted_bots: &[String],
    ) -> Option<ReviewCommentThread> {
        let trusted_comments = node
            .comments
            .nodes
            .iter()
            .map(|comment| comment.is_trusted_author(trusted_bots))
            .collect::<Vec<_>>();
        let mut thread = Self::review_comment_thread_from_node(node);
        thread.comments = std::mem::take(&mut thread.comments)
            .into_iter()
            .zip(trusted_comments)
            .filter_map(|(comment, is_trusted)| is_trusted.then_some(comment))
            .collect();

        (!thread.comments.is_empty() && thread.is_actionable()).then_some(thread)
    }

    /// Loads one pull request's review threads with every comment page.
    async fn fetch_review_thread_nodes(
        operations: &ReviewRequestOperations,
        remote: &ForgeRemote,
        pull_request_number: &str,
    ) -> Result<Vec<GitHubReviewThreadNode>, ReviewRequestError> {
        let threads_output = operations
            .run_review_command(
                remote,
                Self::review_threads_command(remote, pull_request_number),
                "fetch pull-request review threads",
            )
            .await?;
        let mut thread_nodes = map_parse_error(
            ForgeKind::GitHub,
            Self::parse_review_thread_pages(&threads_output.stdout),
        )?;
        Self::load_oversized_thread_comments(operations, remote, &mut thread_nodes).await?;

        Ok(thread_nodes)
    }

    /// Replaces the first comment page of each oversized thread with its
    /// complete comment list.
    async fn load_oversized_thread_comments(
        operations: &ReviewRequestOperations,
        remote: &ForgeRemote,
        thread_nodes: &mut [GitHubReviewThreadNode],
    ) -> Result<(), ReviewRequestError> {
        for thread_node in thread_nodes {
            if !thread_node.comments.page_info.has_next_page {
                continue;
            }

            let comments_output = operations
                .run_review_command(
                    remote,
                    Self::thread_comments_command(remote, &thread_node.id),
                    "fetch review-thread comments",
                )
                .await?;
            thread_node.comments.nodes = map_parse_error(
                ForgeKind::GitHub,
                Self::parse_thread_comment_pages(&comments_output.stdout),
            )?;
        }

        Ok(())
    }

    /// Converts GitHub's diff-side labels into Agentty's normalized anchor
    /// side.
    fn github_anchor_side(node: &GitHubReviewThreadNode) -> ReviewCommentAnchorSide {
        if node.subject_type == "FILE" || node.line.is_none() {
            return ReviewCommentAnchorSide::File;
        }

        match node.diff_side.as_str() {
            "LEFT" => ReviewCommentAnchorSide::Old,
            _ => ReviewCommentAnchorSide::New,
        }
    }

    /// Builds one `gh api graphql` mutation that replies to a review thread.
    fn reply_to_thread_command(remote: &ForgeRemote, thread_id: &str, body: &str) -> ForgeCommand {
        Self::github_command(
            remote,
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                Self::host(remote).to_string(),
                "graphql".to_string(),
                "-f".to_string(),
                format!("query={REPLY_TO_THREAD_MUTATION}"),
                "-f".to_string(),
                format!("threadId={thread_id}"),
                "-f".to_string(),
                format!("body={body}"),
            ],
        )
    }

    /// Builds one `gh api graphql` mutation that resolves a review thread.
    fn resolve_thread_command(remote: &ForgeRemote, thread_id: &str) -> ForgeCommand {
        Self::github_command(
            remote,
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                Self::host(remote).to_string(),
                "graphql".to_string(),
                "-f".to_string(),
                format!("query={RESOLVE_THREAD_MUTATION}"),
                "-f".to_string(),
                format!("threadId={thread_id}"),
            ],
        )
    }

    /// Builds one `gh api` request that reruns the failed jobs, and the jobs
    /// that depend on them, of one GitHub Actions workflow run.
    fn rerun_failed_jobs_command(remote: &ForgeRemote, workflow_run_id: &str) -> ForgeCommand {
        Self::github_command(
            remote,
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                Self::host(remote).to_string(),
                "--method".to_string(),
                "POST".to_string(),
                format!(
                    "repos/{}/{}/actions/runs/{workflow_run_id}/rerun-failed-jobs",
                    remote.namespace, remote.project
                ),
            ],
        )
    }

    /// Replaces the first page of rollup contexts with every page when a
    /// required check is missing from it, so readiness never depends on a
    /// truncated check list.
    async fn load_unfetched_required_checks(
        operations: &ReviewRequestOperations,
        remote: &ForgeRemote,
        pull_request_number: &str,
        pull_request: &mut GitHubViewResponse,
    ) -> Result<(), ReviewRequestError> {
        if !pull_request.has_unfetched_required_checks() {
            return Ok(());
        }

        let contexts_output = operations
            .run_review_command(
                remote,
                Self::status_contexts_command(remote, pull_request_number),
                "fetch pull-request status checks",
            )
            .await?;
        pull_request.status_check_rollup = Some(map_parse_error(
            ForgeKind::GitHub,
            Self::parse_status_check_rollup_pages(&contexts_output.stdout),
        )?);

        Ok(())
    }

    /// Rechecks one pull request, then marks a draft ready for review and
    /// merges or queues it as `input.mode` allows.
    ///
    /// Every refusal is decided before anything changes. A failure after a
    /// draft was marked ready for review says that it stays ready.
    async fn merge_pull_request(
        operations: ReviewRequestOperations,
        remote: ForgeRemote,
        input: MergeReviewRequestInput,
    ) -> Result<ReviewRequestMergeOutcome, ReviewRequestError> {
        let pull_request_number = Self::parse_display_id(&input.display_id)?;
        let candidate_output = operations
            .run_review_command(
                &remote,
                Self::pull_request_graphql_command(
                    &remote,
                    PULL_REQUEST_MERGE_CANDIDATE_QUERY,
                    &pull_request_number,
                ),
                "read pull request before merging",
            )
            .await?;
        let (mut candidate, merge_methods) = map_parse_error(
            ForgeKind::GitHub,
            Self::parse_merge_candidate(&candidate_output.stdout),
        )?;
        Self::load_unfetched_required_checks(
            &operations,
            &remote,
            &pull_request_number,
            &mut candidate.status,
        )
        .await?;
        let plan = match candidate.merge_plan(&merge_methods, &input) {
            Ok(plan) => plan,
            Err(reason) => return Ok(ReviewRequestMergeOutcome::Refused { reason }),
        };

        if candidate.status.is_draft {
            Self::mark_pull_request_ready(&operations, &remote, &pull_request_number).await?;
        }
        let outcome = Self::run_merge_plan(&operations, &remote, &pull_request_number, &plan).await;
        if !candidate.status.is_draft {
            return outcome;
        }

        outcome.map_err(|error| Self::stays_ready_for_review_error(&error, &pull_request_number))
    }

    /// Runs `gh pr merge` for `plan`, then reads the pull request back to
    /// tell a merge from a queued pull request.
    async fn run_merge_plan(
        operations: &ReviewRequestOperations,
        remote: &ForgeRemote,
        pull_request_number: &str,
        plan: &GitHubMergePlan,
    ) -> Result<ReviewRequestMergeOutcome, ReviewRequestError> {
        operations
            .run_review_command(
                remote,
                Self::merge_command(remote, pull_request_number, plan),
                "merge pull request",
            )
            .await?;
        let result_output = operations
            .run_review_command(
                remote,
                Self::pull_request_graphql_command(
                    remote,
                    PULL_REQUEST_MERGE_RESULT_QUERY,
                    pull_request_number,
                ),
                "read pull request after merging",
            )
            .await?;
        let result = map_parse_error(
            ForgeKind::GitHub,
            Self::parse_merge_result(&result_output.stdout),
        )?;

        result.outcome().ok_or_else(|| {
            operation_failed(
                ForgeKind::GitHub,
                format!(
                    "GitHub accepted the merge, but pull request #{pull_request_number} is \
                     neither merged nor queued"
                ),
            )
        })
    }

    /// Returns `error` with the note that the draft pull request it failed
    /// on was marked ready for review and stays ready.
    fn stays_ready_for_review_error(
        error: &ReviewRequestError,
        pull_request_number: &str,
    ) -> ReviewRequestError {
        let detail = match error {
            ReviewRequestError::OperationFailed { message, .. } => message.clone(),
            other => other.detail_message(),
        };

        operation_failed(
            ForgeKind::GitHub,
            format!(
                "{detail}\nPull request #{pull_request_number} was marked ready for review and \
                 stays ready for review."
            ),
        )
    }

    /// Parses the pre-merge status of one pull request and the merge
    /// methods its repository allows.
    fn parse_merge_candidate(
        stdout: &str,
    ) -> Result<(GitHubMergeCandidate, GitHubMergeMethods), String> {
        let response: GitHubMergeCandidateEnvelope = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitHub pull-request merge response: {error}"))?;
        let repository = response
            .data
            .and_then(|data| data.repository)
            .ok_or_else(|| {
                "GitHub pull-request merge response is missing a repository".to_string()
            })?;
        let candidate = repository.pull_request.ok_or_else(|| {
            "GitHub pull-request merge response is missing a pull request".to_string()
        })?;

        Ok((candidate, repository.merge_methods))
    }

    /// Parses the state of one pull request read after `gh pr merge`.
    fn parse_merge_result(stdout: &str) -> Result<GitHubMergeResult, String> {
        let response: GitHubMergeResultEnvelope = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitHub pull-request merge result: {error}"))?;

        response
            .data
            .and_then(|data| data.repository)
            .and_then(|repository| repository.pull_request)
            .ok_or_else(|| "GitHub pull-request merge result is missing a pull request".to_string())
    }

    /// Builds the `gh pr ready` command that marks a draft ready for review.
    fn ready_for_review_command(remote: &ForgeRemote, pull_request_number: &str) -> ForgeCommand {
        Self::github_command(
            remote,
            vec![
                "pr".to_string(),
                "ready".to_string(),
                pull_request_number.to_string(),
                "--repo".to_string(),
                Self::repository(remote),
            ],
        )
    }

    /// Builds the `gh pr merge` command for `plan`.
    ///
    /// `--match-head-commit` makes GitHub refuse the merge when a commit
    /// lands after the recheck. A pull request that joins a merge queue
    /// takes no merge method, since the queue sets it.
    fn merge_command(
        remote: &ForgeRemote,
        pull_request_number: &str,
        plan: &GitHubMergePlan,
    ) -> ForgeCommand {
        let mut arguments = vec![
            "pr".to_string(),
            "merge".to_string(),
            pull_request_number.to_string(),
            "--repo".to_string(),
            Self::repository(remote),
        ];
        if let Some(method) = plan.method {
            arguments.push(method.flag().to_string());
        }
        if plan.bypasses_protections {
            arguments.push("--admin".to_string());
        }
        arguments.extend(["--match-head-commit".to_string(), plan.head_commit.clone()]);

        Self::github_command(remote, arguments)
    }
}

impl ReviewRequestAdapter for GitHubReviewRequestAdapter {
    fn ensure_authenticated(
        &self,
        remote: &ForgeRemote,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        self.operations
            .ensure_authenticated_future(remote.clone(), Self::auth_status_command)
    }

    /// Finds one existing pull request for `source_branch`.
    fn find_authenticated_by_source_branch(
        &self,
        remote: ForgeRemote,
        source_branch: String,
    ) -> ForgeFuture<Result<Option<ReviewRequestSummary>, ReviewRequestError>> {
        let adapter = self.clone();

        self.operations.find_by_source_branch_future(
            remote,
            source_branch,
            Self::lookup_command,
            "find pull request",
            Self::parse_lookup_display_id,
            move |remote, display_id| {
                adapter.refresh_authenticated_review_request(remote, display_id)
            },
        )
    }

    /// Lists the pull requests of `source_branch` in any state.
    fn find_all_authenticated_by_source_branch(
        &self,
        remote: ForgeRemote,
        source_branch: String,
    ) -> ForgeFuture<Result<Vec<ReviewRequestHead>, ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            let output = operations
                .run_review_command(
                    &remote,
                    Self::lookup_all_command(&remote, &source_branch),
                    "list pull requests",
                )
                .await?;

            map_parse_error(
                ForgeKind::GitHub,
                Self::parse_review_request_heads(&output.stdout, &remote),
            )
        })
    }

    /// Reads one pull request in any state.
    fn authenticated_review_request_head(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestHead, ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            let number = Self::parse_display_id(&display_id)?;
            let output = operations
                .run_review_command(
                    &remote,
                    Self::head_command(&remote, &number),
                    "read pull request",
                )
                .await?;

            map_parse_error(
                ForgeKind::GitHub,
                Self::parse_review_request_head(&output.stdout, &remote, &number),
            )
        })
    }

    /// Creates one new draft pull request from `input`.
    fn create_authenticated_review_request(
        &self,
        remote: ForgeRemote,
        input: CreateReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>> {
        let adapter = self.clone();
        let operations = self.operations.clone();

        Box::pin(async move {
            let source_branch = input.source_branch.clone();
            let create_command = Self::create_command(&remote, &input);
            operations
                .run_review_command(&remote, create_command, "create pull request")
                .await?;

            adapter
                .find_authenticated_by_source_branch(remote, source_branch)
                .await?
                .ok_or_else(|| {
                    operation_failed(
                        ForgeKind::GitHub,
                        "GitHub pull request was created but could not be reloaded",
                    )
                })
        })
    }

    /// Refreshes one existing pull request by display id.
    ///
    /// Fetches every rollup context page only when a required check is
    /// missing from the first page, so bypass readiness never depends on a
    /// truncated check list.
    fn refresh_authenticated_review_request(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            let pull_request_number = Self::parse_display_id(&display_id)?;
            let output = operations
                .run_review_command(
                    &remote,
                    Self::view_command(&remote, &pull_request_number),
                    "refresh pull request",
                )
                .await?;
            let mut pull_request = map_parse_error(
                ForgeKind::GitHub,
                Self::parse_view_pull_request(&output.stdout),
            )?;
            Self::load_unfetched_required_checks(
                &operations,
                &remote,
                &pull_request_number,
                &mut pull_request,
            )
            .await?;

            Ok(pull_request.into_summary())
        })
    }

    /// Rechecks one pull request and merges or queues it.
    fn merge_authenticated_review_request(
        &self,
        remote: ForgeRemote,
        input: MergeReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestMergeOutcome, ReviewRequestError>> {
        Box::pin(Self::merge_pull_request(
            self.operations.clone(),
            remote,
            input,
        ))
    }

    /// Loads current pull-request title/body metadata.
    fn authenticated_review_request_metadata(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestMetadata, ReviewRequestError>> {
        self.operations.review_request_metadata_future(
            remote,
            display_id,
            &Self::metadata_sync_config(),
        )
    }

    /// Checks the current pull-request title/body and updates fields that still
    /// match the reconciled input.
    fn sync_authenticated_review_request_metadata(
        &self,
        remote: ForgeRemote,
        display_id: String,
        input: UpdateReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>> {
        let adapter = self.clone();

        self.operations.sync_review_request_metadata_future(
            remote,
            display_id,
            input,
            &Self::metadata_sync_config(),
            move |remote, display_id| {
                adapter.refresh_authenticated_review_request(remote, display_id)
            },
        )
    }

    /// Fetches the review-comment snapshot for one existing pull request by
    /// display id through GitHub's GraphQL API.
    ///
    /// Returns both inline review threads anchored to diff lines and the
    /// review-request-wide "conversation" comments that are not anchored to a
    /// file or line.
    fn fetch_authenticated_review_comment_snapshot(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewCommentSnapshot, ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            let pull_request_number = Self::parse_display_id(&display_id)?;
            let threads_output = operations
                .run_review_command(
                    &remote,
                    Self::review_threads_command(&remote, &pull_request_number),
                    "fetch pull-request review threads",
                )
                .await?;
            let mut thread_nodes = map_parse_error(
                ForgeKind::GitHub,
                Self::parse_review_thread_pages(&threads_output.stdout),
            )?;
            let comments_output = operations
                .run_review_command(
                    &remote,
                    Self::pull_request_comments_command(&remote, &pull_request_number),
                    "fetch pull-request conversation comments",
                )
                .await?;
            let pr_level_comments = map_parse_error(
                ForgeKind::GitHub,
                Self::parse_pull_request_comment_pages(&comments_output.stdout),
            )?;

            Self::load_oversized_thread_comments(&operations, &remote, &mut thread_nodes).await?;

            Ok(ReviewCommentSnapshot {
                pr_level_comments,
                threads: thread_nodes
                    .into_iter()
                    .map(Self::review_comment_thread_from_node)
                    .collect(),
            })
        })
    }

    /// Fetches head-commit, mergeability, and every page of check facts
    /// through one paginated GraphQL query, without the review-thread query.
    /// Every failed check is reported, since no bot is trusted here.
    fn fetch_authenticated_review_request_checks(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestAttention, ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            let pull_request_number = Self::parse_display_id(&display_id)?;

            Self::fetch_attention_checks(&operations, &remote, &pull_request_number, &[]).await
        })
    }

    /// Fetches head-commit, mergeability, and every page of check facts
    /// through one paginated GraphQL query, then the review threads awaiting a
    /// response from trusted authors.
    fn fetch_authenticated_review_request_attention(
        &self,
        remote: ForgeRemote,
        display_id: String,
        trusted_bots: Vec<String>,
    ) -> ForgeFuture<Result<ReviewRequestAttention, ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            let pull_request_number = Self::parse_display_id(&display_id)?;
            let mut attention = Self::fetch_attention_checks(
                &operations,
                &remote,
                &pull_request_number,
                &trusted_bots,
            )
            .await?;
            attention.review_threads =
                Self::fetch_review_thread_nodes(&operations, &remote, &pull_request_number)
                    .await?
                    .into_iter()
                    .filter_map(|node| Self::trusted_review_thread_from_node(node, &trusted_bots))
                    .collect();

            Ok(attention)
        })
    }

    /// Reruns the failed jobs of each GitHub Actions workflow run.
    fn rerun_authenticated_failed_checks(
        &self,
        remote: ForgeRemote,
        rerun_ids: Vec<String>,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        self.operations.rerun_failed_checks_future(
            remote,
            rerun_ids,
            Self::rerun_failed_jobs_command,
            "rerun failed workflow-run jobs",
        )
    }

    fn reply_to_authenticated_thread(
        &self,
        remote: ForgeRemote,
        display_id: String,
        thread_id: String,
        body: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            Self::parse_display_id(&display_id)?;
            operations
                .run_review_command(
                    &remote,
                    Self::reply_to_thread_command(&remote, &thread_id, &body),
                    "reply to pull-request review thread",
                )
                .await?;

            Ok(())
        })
    }

    fn resolve_authenticated_thread(
        &self,
        remote: ForgeRemote,
        display_id: String,
        thread_id: String,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            Self::parse_display_id(&display_id)?;
            operations
                .run_review_command(
                    &remote,
                    Self::resolve_thread_command(&remote, &thread_id),
                    "resolve pull-request review thread",
                )
                .await?;

            Ok(())
        })
    }
}

/// Minimal GitHub API lookup payload used to find an existing pull request.
#[derive(Deserialize)]
struct GitHubLookupResponse {
    number: u64,
}

/// The fields of a REST pull request that [`ReviewRequestHead`] reads.
#[derive(Deserialize)]
struct GitHubPullRequestHeadResponse {
    base: GitHubBaseRef,
    draft: bool,
    head: GitHubHeadRef,
    merged_at: Option<String>,
    number: u64,
    state: String,
    title: String,
}

impl GitHubPullRequestHeadResponse {
    /// Whether the pull request's head is a branch of the repository it
    /// asks to merge into, decided inside the answer by repository id, so a
    /// renamed repository answering through its old name still counts and
    /// a fork, or a deleted fork's null repository, does not.
    fn is_from_own_repository(&self) -> bool {
        self.head
            .repo
            .as_ref()
            .is_some_and(|repository| repository.id == self.base.repo.id)
    }

    /// Normalizes the pull request, composing its address from `remote` and
    /// its number.
    fn into_head(self, remote: &ForgeRemote) -> Result<ReviewRequestHead, String> {
        let number = self.number;
        let refused = |what: &str| format!("GitHub pull request #{number} {what}");
        if !is_full_object_id(&self.head.sha) {
            return Err(refused("names no full head commit"));
        }
        if !is_branch_name(&self.base.name) {
            return Err(refused("names a target branch Agentty does not use"));
        }
        let state = match (self.state.as_str(), self.merged_at.is_some()) {
            ("open", _) => ReviewRequestState::Open,
            ("closed", true) => ReviewRequestState::Merged,
            ("closed", false) => ReviewRequestState::Closed,
            _ => return Err(refused("has an unknown state")),
        };

        Ok(ReviewRequestHead {
            display_id: format!("#{number}"),
            head_commit: self.head.sha,
            is_draft: self.draft,
            state,
            target_branch: self.base.name,
            title: self.title,
            web_url: remote.review_request_number_url(number),
        })
    }
}

/// The branch a REST pull request merges into, and its repository.
#[derive(Deserialize)]
struct GitHubBaseRef {
    #[serde(rename = "ref")]
    name: String,
    repo: GitHubRepository,
}

/// The commit a REST pull request shows, and the repository it is in, null
/// once that repository was deleted.
#[derive(Deserialize)]
struct GitHubHeadRef {
    repo: Option<GitHubRepository>,
    sha: String,
}

/// The repository a REST pull request's head or base is in.
#[derive(Deserialize)]
struct GitHubRepository {
    id: u64,
}

/// GraphQL response envelope for review-threads queries.
#[derive(Deserialize)]
struct GitHubReviewThreadsEnvelope {
    data: Option<GitHubReviewThreadsData>,
}

/// GraphQL `data` payload with the repository pull-request tree.
#[derive(Deserialize)]
struct GitHubReviewThreadsData {
    repository: Option<GitHubReviewThreadsRepository>,
}

/// GraphQL repository node carrying the pull-request field.
#[derive(Deserialize)]
struct GitHubReviewThreadsRepository {
    #[serde(rename = "pullRequest")]
    pull_request: Option<GitHubReviewThreadsPullRequest>,
}

/// GraphQL pull-request node carrying the review-threads connection.
#[derive(Deserialize)]
struct GitHubReviewThreadsPullRequest {
    #[serde(rename = "reviewThreads")]
    review_threads: GitHubReviewThreadsConnection,
}

/// GraphQL `reviewThreads` connection carrying the thread `nodes`.
#[derive(Deserialize)]
struct GitHubReviewThreadsConnection {
    nodes: Vec<GitHubReviewThreadNode>,
}

/// One GraphQL review-thread node.
#[derive(Deserialize)]
struct GitHubReviewThreadNode {
    comments: GitHubReviewCommentsConnection,
    #[serde(rename = "diffSide")]
    diff_side: String,
    id: String,
    #[serde(rename = "isOutdated")]
    is_outdated: bool,
    #[serde(rename = "isResolved")]
    is_resolved: bool,
    line: Option<u32>,
    path: String,
    #[serde(rename = "startLine")]
    start_line: Option<u32>,
    #[serde(rename = "subjectType")]
    subject_type: String,
}

/// GraphQL `comments` connection for one review thread.
#[derive(Deserialize)]
struct GitHubReviewCommentsConnection {
    nodes: Vec<GitHubReviewCommentNode>,
    #[serde(rename = "pageInfo")]
    page_info: GitHubPageInfo,
}

/// GraphQL pagination state used to identify oversized nested connections.
#[derive(Deserialize)]
struct GitHubPageInfo {
    #[serde(rename = "hasNextPage")]
    has_next_page: bool,
}

/// GraphQL response envelope for pull-request conversation comments.
#[derive(Deserialize)]
struct GitHubPullRequestCommentsEnvelope {
    data: Option<GitHubPullRequestCommentsData>,
}

/// GraphQL `data` payload for pull-request conversation comments.
#[derive(Deserialize)]
struct GitHubPullRequestCommentsData {
    repository: Option<GitHubPullRequestCommentsRepository>,
}

/// GraphQL repository node carrying pull-request conversation comments.
#[derive(Deserialize)]
struct GitHubPullRequestCommentsRepository {
    #[serde(rename = "pullRequest")]
    pull_request: Option<GitHubPullRequestCommentsPullRequest>,
}

/// GraphQL pull-request node carrying its conversation-comment connection.
#[derive(Deserialize)]
struct GitHubPullRequestCommentsPullRequest {
    comments: GitHubReviewCommentsConnection,
}

/// GraphQL response envelope for one review thread's comments.
#[derive(Deserialize)]
struct GitHubThreadCommentsEnvelope {
    data: Option<GitHubThreadCommentsData>,
}

/// GraphQL `data` payload for one review thread's comments.
#[derive(Deserialize)]
struct GitHubThreadCommentsData {
    node: Option<GitHubThreadCommentsNode>,
}

/// GraphQL review-thread node carrying its complete comments connection.
#[derive(Deserialize)]
struct GitHubThreadCommentsNode {
    comments: GitHubReviewCommentsConnection,
}

/// One GraphQL review-comment node.
#[derive(Deserialize)]
struct GitHubReviewCommentNode {
    author: Option<GitHubReviewCommentAuthor>,
    #[serde(default, rename = "authorAssociation")]
    author_association: Option<String>,
    body: String,
    #[serde(default, rename = "viewerDidAuthor")]
    viewer_did_author: bool,
}

impl GitHubReviewCommentNode {
    /// Returns whether the authenticated user wrote this comment, GitHub
    /// reports its author as a repository owner, organization member, or
    /// collaborator, or its author is a bot account listed in
    /// `trusted_bots`.
    ///
    /// Previous contributors stay untrusted: GitHub reports that association
    /// for anyone with a merged commit, with or without write access. A user
    /// account sharing a trusted bot's login stays untrusted too.
    fn is_trusted_author(&self, trusted_bots: &[String]) -> bool {
        self.viewer_did_author
            || matches!(
                self.author_association.as_deref(),
                Some("OWNER" | "MEMBER" | "COLLABORATOR")
            )
            || self.author.as_ref().is_some_and(|author| {
                author.typename == "Bot" && trusted_bots.contains(&author.login)
            })
    }
}

/// GraphQL author node for a review comment. The `ghost` author is the only
/// case where `author` is `null` on GitHub today.
#[derive(Deserialize)]
struct GitHubReviewCommentAuthor {
    login: String,
    /// GraphQL actor type, such as `User` or `Bot`.
    #[serde(default, rename = "__typename")]
    typename: String,
}

/// Outer GraphQL attention response returned by `gh api graphql`.
#[derive(Deserialize)]
struct GitHubAttentionEnvelope {
    data: Option<GitHubAttentionData>,
}

/// GraphQL `data` payload for the attention query.
#[derive(Deserialize)]
struct GitHubAttentionData {
    repository: Option<GitHubAttentionRepository>,
}

/// GraphQL repository node carrying the attention pull-request field.
#[derive(Deserialize)]
struct GitHubAttentionRepository {
    #[serde(rename = "pullRequest")]
    pull_request: Option<GitHubAttentionPullRequest>,
}

/// GitHub pull-request facts returned by the attention query.
#[derive(Deserialize)]
struct GitHubAttentionPullRequest {
    #[serde(rename = "headRefOid")]
    head_ref_oid: String,
    mergeable: Option<String>,
    #[serde(rename = "statusCheckRollup")]
    status_check_rollup: Option<GitHubCheckRollup>,
}

/// Check and commit-status rollup for the pull-request head.
#[derive(Deserialize)]
struct GitHubCheckRollup {
    contexts: GitHubCheckContextConnection,
}

/// One page of check runs and commit statuses in a rollup.
#[derive(Deserialize)]
struct GitHubCheckContextConnection {
    nodes: Vec<Option<GitHubCheckContextNode>>,
}

/// How one completed check that did not fail counts toward a green pull
/// request.
enum GitHubSettledCheck {
    /// The check succeeded.
    Succeeded,
    /// The check was skipped or completed neutral.
    Skipped,
    /// The check was cancelled or waits for a person.
    Held(ReviewCheckHold),
}

/// One check run or commit status. Check runs carry `name`, `status`,
/// `conclusion`, `detailsUrl`, and their reporting app; status contexts carry
/// `context`, `state`, and `targetUrl`.
#[derive(Deserialize)]
struct GitHubCheckContextNode {
    #[serde(default, rename = "checkSuite")]
    check_suite: Option<GitHubCheckSuite>,
    conclusion: Option<String>,
    context: Option<String>,
    #[serde(rename = "detailsUrl")]
    details_url: Option<String>,
    name: Option<String>,
    state: Option<String>,
    status: Option<String>,
    #[serde(rename = "targetUrl")]
    target_url: Option<String>,
    #[serde(rename = "__typename")]
    typename: String,
}

impl GitHubCheckContextNode {
    /// Returns whether this check run was reported by an app whose bot login
    /// is listed in `trusted_bots`. A GitHub App's bot login is its slug.
    fn is_reported_by(&self, trusted_bots: &[String]) -> bool {
        self.check_suite
            .as_ref()
            .and_then(|check_suite| check_suite.app.as_ref())
            .is_some_and(|app| trusted_bots.contains(&app.slug))
    }

    /// Returns the normalized failure when this completed check failed.
    ///
    /// Cancelled, skipped, neutral, stale, and action-required check runs and
    /// expected commit statuses are not failures.
    /// Only a GitHub Actions check run carries a rerun id: the id of its
    /// workflow run.
    fn failure(&self) -> Option<ReviewCheckFailure> {
        let rerun_id = self.workflow_run_id();
        let (name, outcome, web_url) = match self.typename.as_str() {
            "CheckRun" if self.status.as_deref() == Some("COMPLETED") => (
                self.name.as_deref(),
                self.conclusion.as_deref().filter(|conclusion| {
                    matches!(*conclusion, "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE")
                })?,
                self.details_url.as_deref(),
            ),
            "StatusContext" => (
                self.context.as_deref(),
                self.state
                    .as_deref()
                    .filter(|state| matches!(*state, "FAILURE" | "ERROR"))?,
                self.target_url.as_deref(),
            ),
            _ => return None,
        };

        Some(ReviewCheckFailure {
            name: name.unwrap_or_default().to_string(),
            outcome: normalize_provider_label(outcome),
            rerun_id,
            web_url: web_url
                .filter(|web_url| !web_url.is_empty())
                .map(str::to_string),
        })
    }

    /// Returns the workflow run id of a GitHub Actions check run, read from
    /// its details URL.
    ///
    /// The id comes from the URL rather than the GraphQL `workflowRun` field
    /// so the attention query needs no Actions read permission. Check runs
    /// from other apps, and URLs without a numeric run id, have none.
    fn workflow_run_id(&self) -> Option<String> {
        if !self.is_reported_by(&[GITHUB_ACTIONS_APP_SLUG.to_string()]) {
            return None;
        }
        let (_, run_path) = self
            .details_url
            .as_deref()?
            .split_once(WORKFLOW_RUN_URL_SEGMENT)?;
        let workflow_run_id = run_path.split(['/', '?', '#']).next().filter(|run_id| {
            !run_id.is_empty() && run_id.bytes().all(|byte| byte.is_ascii_digit())
        })?;

        Some(workflow_run_id.to_string())
    }

    /// Returns how this completed check counts toward a green pull request,
    /// or `None` when it is pending, failed, or of a kind this adapter does
    /// not recognize.
    ///
    /// A check run concluded `SUCCESS`, or a `SUCCESS` status, succeeded;
    /// `NEUTRAL` and `SKIPPED` count as skipped; `CANCELLED` and `STALE` are
    /// held as cancelled; `ACTION_REQUIRED`, and any conclusion this adapter
    /// does not know, are held for a person.
    fn settled_outcome(&self) -> Option<GitHubSettledCheck> {
        match self.typename.as_str() {
            "CheckRun" if self.status.as_deref() == Some("COMPLETED") => {
                let reason = match self.conclusion.as_deref() {
                    Some("SUCCESS") => return Some(GitHubSettledCheck::Succeeded),
                    Some("NEUTRAL" | "SKIPPED") => return Some(GitHubSettledCheck::Skipped),
                    Some("FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE") => return None,
                    Some("CANCELLED" | "STALE") => ReviewCheckHoldReason::Cancelled,
                    _ => ReviewCheckHoldReason::WaitsForPerson,
                };

                Some(GitHubSettledCheck::Held(ReviewCheckHold {
                    name: self.name.clone().unwrap_or_default(),
                    reason,
                    web_url: self
                        .details_url
                        .clone()
                        .filter(|web_url| !web_url.is_empty()),
                }))
            }
            "StatusContext" if self.state.as_deref() == Some("SUCCESS") => {
                Some(GitHubSettledCheck::Succeeded)
            }
            _ => None,
        }
    }

    /// Returns whether this check is still queued, running, or, for a
    /// required commit status, expected but not reported yet.
    fn is_pending(&self) -> bool {
        match self.typename.as_str() {
            "CheckRun" => self.status.as_deref() != Some("COMPLETED"),
            "StatusContext" => matches!(self.state.as_deref(), Some("PENDING" | "EXPECTED")),
            _ => false,
        }
    }
}

/// Check suite that owns one check run.
#[derive(Deserialize)]
struct GitHubCheckSuite {
    /// App that reported the suite; absent for suites without an app.
    app: Option<GitHubCheckApp>,
}

/// GitHub App that reported one check suite.
#[derive(Deserialize)]
struct GitHubCheckApp {
    slug: String,
}

/// Outer GraphQL status response returned by `gh api graphql`.
#[derive(Deserialize)]
struct GitHubViewEnvelope {
    data: Option<GitHubViewData>,
}

#[derive(Deserialize)]
struct GitHubViewData {
    repository: Option<GitHubViewRepository>,
}

#[derive(Deserialize)]
struct GitHubViewRepository {
    #[serde(rename = "pullRequest")]
    pull_request: Option<GitHubViewResponse>,
}

/// GitHub pull-request status payload returned by the compact GraphQL query.
#[derive(Deserialize)]
struct GitHubViewResponse {
    #[serde(rename = "baseRef")]
    base_ref: Option<GitHubBaseRefStatus>,
    #[serde(rename = "baseRefName")]
    base_ref_name: String,
    #[serde(rename = "headRefName")]
    head_ref_name: String,
    #[serde(rename = "isDraft")]
    is_draft: bool,
    #[serde(default, rename = "isInMergeQueue")]
    is_in_merge_queue: bool,
    mergeable: Option<String>,
    #[serde(rename = "mergeStateStatus")]
    merge_state_status: Option<String>,
    #[serde(rename = "mergedAt")]
    merged_at: Option<String>,
    number: u64,
    #[serde(rename = "reviewDecision")]
    review_decision: Option<String>,
    #[serde(rename = "reviewThreads")]
    review_threads: Option<GitHubReviewThreadStatusConnection>,
    state: String,
    #[serde(rename = "statusCheckRollup")]
    status_check_rollup: Option<GitHubStatusCheckRollup>,
    title: String,
    url: String,
    #[serde(default, rename = "viewerCanMergeAsAdmin")]
    viewer_can_merge_as_admin: bool,
}

impl GitHubViewResponse {
    /// Returns whether a passing rollup lacks a required check that a later
    /// contexts page may still report.
    fn has_unfetched_required_checks(&self) -> bool {
        self.unreported_required_check_count()
            .is_some_and(|count| count > 0)
            && self
                .status_check_rollup
                .as_ref()
                .is_some_and(GitHubStatusCheckRollup::has_next_contexts_page)
    }

    /// Converts the status payload into the normalized summary.
    fn into_summary(self) -> ReviewRequestSummary {
        let state = self.review_request_state();
        let status_summary = self.status_summary();

        ReviewRequestSummary {
            display_id: format!("#{}", self.number),
            forge_kind: ForgeKind::GitHub,
            source_branch: self.head_ref_name,
            state,
            status_summary,
            target_branch: self.base_ref_name,
            title: self.title,
            web_url: self.url,
        }
    }

    /// Maps GitHub state fields into the normalized review-request state.
    fn review_request_state(&self) -> ReviewRequestState {
        if self.merged_at.is_some() || self.state == "MERGED" {
            return ReviewRequestState::Merged;
        }

        if self.state == "CLOSED" {
            return ReviewRequestState::Closed;
        }

        ReviewRequestState::Open
    }

    /// Formats the provider-specific status summary for the UI.
    fn status_summary(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.is_draft {
            parts.push("Draft".to_string());
        }

        if let Some(review_summary) = Self::review_decision_summary(self.review_decision.as_deref())
        {
            parts.push(review_summary);
        }

        if let Some(merge_summary) = Self::merge_state_summary(self.merge_state_status.as_deref()) {
            parts.push(merge_summary);
        }

        if self.is_in_merge_queue && self.state == "OPEN" {
            parts.push(ReviewRequestSummary::GITHUB_MERGE_QUEUE_STATUS_COMPONENT.to_string());
        } else if self.is_ready() {
            parts.push(ReviewRequestSummary::GITHUB_READY_STATUS_COMPONENT.to_string());
        } else if self.is_bypass_ready() {
            parts.push(ReviewRequestSummary::GITHUB_BYPASS_READY_STATUS_COMPONENT.to_string());
        }

        status_summary_parts(&parts)
    }

    /// Rely on GitHub's merge state to apply the repository's merge rules.
    fn is_ready(&self) -> bool {
        self.is_open_non_draft() && self.merge_state_status.as_deref() == Some("CLEAN")
    }

    /// Returns whether the viewer may merge by bypassing branch protections
    /// once checks pass.
    ///
    /// A published pull request qualifies when only a required approval
    /// blocks it. A draft qualifies when it has no merge conflicts and no
    /// unresolved review threads, regardless of approval or branch freshness.
    fn is_bypass_ready(&self) -> bool {
        let is_unblocked = if self.is_draft {
            self.mergeable.as_deref() == Some("MERGEABLE") && self.has_only_resolved_threads()
        } else {
            self.merge_state_status.as_deref() == Some("BLOCKED")
                && self.review_decision.as_deref() == Some("REVIEW_REQUIRED")
        };

        self.state == "OPEN"
            && self.viewer_can_merge_as_admin
            && is_unblocked
            && self.has_passing_required_checks()
    }

    /// Returns whether every reported check passed and every required status
    /// check of the base branch has reported.
    ///
    /// GitHub's rollup aggregates only reported checks, so it stays `SUCCESS`
    /// while a required check is still expected. Missing or partial rule data
    /// counts as an unreported required check.
    fn has_passing_required_checks(&self) -> bool {
        self.unreported_required_check_count() == Some(0)
    }

    /// Counts required checks missing from a passing rollup.
    ///
    /// Returns `None` when the rollup did not pass or the base branch's
    /// required checks are unknown.
    fn unreported_required_check_count(&self) -> Option<usize> {
        let rollup = self
            .status_check_rollup
            .as_ref()
            .filter(|rollup| rollup.state == "SUCCESS")?;
        let required_contexts = self
            .base_ref
            .as_ref()
            .and_then(GitHubBaseRefStatus::required_status_check_contexts)?;
        let reported_contexts = rollup.reported_contexts();

        Some(
            required_contexts
                .iter()
                .filter(|required_context| !reported_contexts.contains(required_context))
                .count(),
        )
    }

    /// Returns whether every review thread is known and resolved.
    ///
    /// A missing connection or one with more threads than the fetched page
    /// counts as unresolved so readiness never relies on partial data.
    fn has_only_resolved_threads(&self) -> bool {
        self.review_threads.as_ref().is_some_and(|threads| {
            threads.nodes.len() == threads.total_count
                && threads.nodes.iter().all(|thread| thread.is_resolved)
        })
    }

    /// Returns whether the pull request is open and published for review.
    fn is_open_non_draft(&self) -> bool {
        self.state == "OPEN" && !self.is_draft
    }

    /// Formats one GitHub review-decision label for the UI.
    fn review_decision_summary(review_decision: Option<&str>) -> Option<String> {
        match review_decision {
            Some("APPROVED") => Some("Approved".to_string()),
            Some("CHANGES_REQUESTED") => Some("Changes requested".to_string()),
            Some("REVIEW_REQUIRED") => Some("Review required".to_string()),
            Some(other) => Some(normalize_provider_label(other)),
            None => None,
        }
    }

    /// Formats one GitHub merge-state label for the UI.
    fn merge_state_summary(merge_state_status: Option<&str>) -> Option<String> {
        match merge_state_status {
            Some("BLOCKED") => Some("Blocked".to_string()),
            Some("CLEAN") => Some("Mergeable".to_string()),
            Some("DIRTY") => Some("Conflicts".to_string()),
            Some("HAS_HOOKS") => Some("Hooks pending".to_string()),
            Some("UNSTABLE") => Some("Checks pending".to_string()),
            Some("UNKNOWN") | None => None,
            Some(other) => Some(normalize_provider_label(other)),
        }
    }
}

/// Outer GraphQL response of the pre-merge query.
#[derive(Deserialize)]
struct GitHubMergeCandidateEnvelope {
    data: Option<GitHubMergeCandidateData>,
}

/// GraphQL `data` payload of the pre-merge query.
#[derive(Deserialize)]
struct GitHubMergeCandidateData {
    repository: Option<GitHubMergeCandidateRepository>,
}

/// Repository node of the pre-merge query.
#[derive(Deserialize)]
struct GitHubMergeCandidateRepository {
    #[serde(flatten)]
    merge_methods: GitHubMergeMethods,
    #[serde(rename = "pullRequest")]
    pull_request: Option<GitHubMergeCandidate>,
}

/// Merge methods a repository allows for its pull requests.
#[derive(Debug, Deserialize, Eq, PartialEq)]
struct GitHubMergeMethods {
    #[serde(default, rename = "mergeCommitAllowed")]
    merge_commit_allowed: bool,
    #[serde(default, rename = "rebaseMergeAllowed")]
    rebase_merge_allowed: bool,
    #[serde(default, rename = "squashMergeAllowed")]
    squash_merge_allowed: bool,
}

impl GitHubMergeMethods {
    /// Returns the allowed method closest to Agentty's own squash merge:
    /// squash, then a merge commit, then rebase.
    fn preferred(&self) -> Option<GitHubMergeMethod> {
        [
            (self.squash_merge_allowed, GitHubMergeMethod::Squash),
            (self.merge_commit_allowed, GitHubMergeMethod::Merge),
            (self.rebase_merge_allowed, GitHubMergeMethod::Rebase),
        ]
        .into_iter()
        .find_map(|(is_allowed, method)| is_allowed.then_some(method))
    }
}

/// One `gh pr merge` merge method.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GitHubMergeMethod {
    Merge,
    Rebase,
    Squash,
}

impl GitHubMergeMethod {
    /// Returns the `gh pr merge` flag that selects this method.
    fn flag(self) -> &'static str {
        match self {
            Self::Merge => "--merge",
            Self::Rebase => "--rebase",
            Self::Squash => "--squash",
        }
    }
}

/// How one rechecked pull request merges.
#[derive(Debug, Eq, PartialEq)]
struct GitHubMergePlan {
    /// Whether the merge bypasses branch protections and any merge queue.
    bypasses_protections: bool,
    /// Head commit the recheck saw, which the merge must still match.
    head_commit: String,
    /// Merge method to request; `None` when the pull request joins a merge
    /// queue, which sets the method itself.
    method: Option<GitHubMergeMethod>,
}

/// Pull-request status read immediately before a merge.
#[derive(Deserialize)]
struct GitHubMergeCandidate {
    #[serde(rename = "autoMergeRequest")]
    auto_merge_request: Option<serde::de::IgnoredAny>,
    #[serde(rename = "headRefOid")]
    head_ref_oid: String,
    #[serde(default, rename = "isMergeQueueEnabled")]
    is_merge_queue_enabled: bool,
    #[serde(flatten)]
    status: GitHubViewResponse,
}

impl GitHubMergeCandidate {
    /// Returns how this pull request merges for `input`, or why it may not.
    ///
    /// Readiness follows the same rules as the status a refresh reports, so
    /// a merge runs only while the pull request is still what the caller
    /// saw: still open, not queued, at the expected head, and ready for the
    /// requested mode.
    fn merge_plan(
        &self,
        merge_methods: &GitHubMergeMethods,
        input: &MergeReviewRequestInput,
    ) -> Result<GitHubMergePlan, String> {
        let number = self.status.number;
        match self.status.review_request_state() {
            ReviewRequestState::Merged => {
                return Err(format!("Pull request #{number} is already merged"));
            }
            ReviewRequestState::Closed => return Err(format!("Pull request #{number} is closed")),
            ReviewRequestState::Open => {}
        }
        if self.status.is_in_merge_queue {
            return Err(format!(
                "Pull request #{number} is already in the merge queue"
            ));
        }
        if self.auto_merge_request.is_some() {
            return Err(format!(
                "Pull request #{number} is already set to merge automatically"
            ));
        }
        if let Some(expected_head_commit) = input.expected_head_commit.as_deref()
            && expected_head_commit != self.head_ref_oid
        {
            return Err(format!(
                "Pull request #{number} is at commit `{}`, not `{}`; push or sync the branch, \
                 then merge again",
                short_commit(&self.head_ref_oid),
                short_commit(expected_head_commit),
            ));
        }

        let (bypasses_protections, joins_merge_queue) = match input.mode {
            ReviewRequestMergeMode::Ready if self.status.is_ready() => {
                (false, self.is_merge_queue_enabled)
            }
            ReviewRequestMergeMode::Bypass if self.status.is_ready() => {
                return Err(format!(
                    "Pull request #{number} is now ready to merge without bypassing branch \
                     protections; merge it without bypass"
                ));
            }
            ReviewRequestMergeMode::Bypass if self.status.is_bypass_ready() => (true, false),
            ReviewRequestMergeMode::Ready | ReviewRequestMergeMode::Bypass => {
                return Err(self.not_ready_reason(input.mode));
            }
        };
        let method = if joins_merge_queue {
            None
        } else {
            Some(merge_methods.preferred().ok_or_else(|| {
                format!("The repository of pull request #{number} allows no merge method")
            })?)
        };

        Ok(GitHubMergePlan {
            bypasses_protections,
            head_commit: self.head_ref_oid.clone(),
            method,
        })
    }

    /// Explains that the pull request is no longer ready for `mode`, with
    /// the status a refresh would show now.
    fn not_ready_reason(&self, mode: ReviewRequestMergeMode) -> String {
        let readiness = match mode {
            ReviewRequestMergeMode::Bypass => "ready to merge with bypass",
            ReviewRequestMergeMode::Ready => "ready to merge",
        };
        let status = self
            .status
            .status_summary()
            .unwrap_or_else(|| "no status".to_string());

        format!(
            "Pull request #{} is no longer {readiness} ({status})",
            self.status.number
        )
    }
}

/// Returns the abbreviated form of `commit` shown in refusals.
fn short_commit(commit: &str) -> &str {
    commit.get(..SHORT_COMMIT_LENGTH).unwrap_or(commit)
}

/// Outer GraphQL response of the query read after a merge.
#[derive(Deserialize)]
struct GitHubMergeResultEnvelope {
    data: Option<GitHubMergeResultData>,
}

/// GraphQL `data` payload of the query read after a merge.
#[derive(Deserialize)]
struct GitHubMergeResultData {
    repository: Option<GitHubMergeResultRepository>,
}

/// Repository node of the query read after a merge.
#[derive(Deserialize)]
struct GitHubMergeResultRepository {
    #[serde(rename = "pullRequest")]
    pull_request: Option<GitHubMergeResult>,
}

/// Pull-request state read after `gh pr merge` succeeded.
#[derive(Deserialize)]
struct GitHubMergeResult {
    #[serde(rename = "autoMergeRequest")]
    auto_merge_request: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "isInMergeQueue")]
    is_in_merge_queue: bool,
    #[serde(rename = "mergeCommit")]
    merge_commit: Option<GitHubCommitOid>,
    #[serde(rename = "mergedAt")]
    merged_at: Option<String>,
    state: String,
}

impl GitHubMergeResult {
    /// Returns whether the pull request merged or waits to merge, or `None`
    /// when it did neither.
    ///
    /// With a merge queue, `gh pr merge` adds a pull request whose checks
    /// passed to the queue and enables auto-merge for one whose checks have
    /// not, which adds it once they pass; both count as queued.
    fn outcome(self) -> Option<ReviewRequestMergeOutcome> {
        if self.merged_at.is_some() || self.state == "MERGED" {
            return Some(ReviewRequestMergeOutcome::Merged {
                merge_commit: self.merge_commit.map(|commit| commit.oid),
            });
        }

        (self.is_in_merge_queue || self.auto_merge_request.is_some())
            .then_some(ReviewRequestMergeOutcome::Queued)
    }
}

/// Commit node carrying only its object id.
#[derive(Deserialize)]
struct GitHubCommitOid {
    oid: String,
}

/// Aggregate check and commit-status state for the pull-request head.
#[derive(Deserialize)]
struct GitHubStatusCheckRollup {
    contexts: Option<GitHubStatusContextConnection>,
    state: String,
}

impl GitHubStatusCheckRollup {
    /// Returns whether GitHub reported more contexts than the fetched page.
    fn has_next_contexts_page(&self) -> bool {
        self.contexts
            .as_ref()
            .and_then(|contexts| contexts.page_info.as_ref())
            .is_some_and(|page_info| page_info.has_next_page)
    }

    /// Returns the names of check runs and commit statuses reported so far.
    fn reported_contexts(&self) -> Vec<&str> {
        self.contexts
            .iter()
            .flat_map(|contexts| &contexts.nodes)
            .filter_map(GitHubStatusContextNode::label)
            .collect()
    }
}

/// Check runs and commit statuses fetched from the rollup.
#[derive(Deserialize)]
struct GitHubStatusContextConnection {
    nodes: Vec<GitHubStatusContextNode>,
    #[serde(rename = "pageInfo")]
    page_info: Option<GitHubPageInfo>,
}

/// GraphQL response envelope for paginated rollup contexts.
#[derive(Deserialize)]
struct GitHubStatusContextsEnvelope {
    data: Option<GitHubStatusContextsData>,
}

/// GraphQL `data` payload for paginated rollup contexts.
#[derive(Deserialize)]
struct GitHubStatusContextsData {
    repository: Option<GitHubStatusContextsRepository>,
}

/// GraphQL repository node carrying one pull request's rollup contexts.
#[derive(Deserialize)]
struct GitHubStatusContextsRepository {
    #[serde(rename = "pullRequest")]
    pull_request: Option<GitHubStatusContextsPullRequest>,
}

/// GraphQL pull-request node carrying its status-check rollup.
#[derive(Deserialize)]
struct GitHubStatusContextsPullRequest {
    #[serde(rename = "statusCheckRollup")]
    status_check_rollup: Option<GitHubStatusContextsRollup>,
}

/// GraphQL rollup node carrying one page of contexts and the rollup state
/// at the time that page was fetched.
#[derive(Deserialize)]
struct GitHubStatusContextsRollup {
    contexts: GitHubStatusContextConnection,
    state: String,
}

/// One check run (`name`) or commit status (`context`) in the rollup.
#[derive(Deserialize)]
struct GitHubStatusContextNode {
    context: Option<String>,
    name: Option<String>,
}

impl GitHubStatusContextNode {
    /// Returns the name branch rules use to require this check.
    fn label(&self) -> Option<&str> {
        self.name.as_deref().or(self.context.as_deref())
    }
}

/// Required status checks configured for the pull-request base branch.
#[derive(Deserialize)]
struct GitHubBaseRefStatus {
    #[serde(rename = "refUpdateRule")]
    ref_update_rule: Option<GitHubRefUpdateRuleStatus>,
    rules: Option<GitHubRepositoryRuleConnection>,
}

impl GitHubBaseRefStatus {
    /// Returns required check names from branch protection and rulesets.
    ///
    /// Returns `None` when ruleset data is missing or spans more than the
    /// fetched page, so callers never rely on a partial requirement list.
    fn required_status_check_contexts(&self) -> Option<Vec<&str>> {
        let rules = self.rules.as_ref()?;
        if rules.nodes.len() != rules.total_count {
            return None;
        }

        let ruleset_contexts = rules
            .nodes
            .iter()
            .filter_map(|rule| rule.parameters.as_ref())
            .flat_map(|parameters| &parameters.required_status_checks)
            .map(|check| check.context.as_str());
        let protection_contexts = self
            .ref_update_rule
            .iter()
            .flat_map(|rule| rule.required_status_check_contexts.iter().flatten())
            .flatten()
            .map(String::as_str);

        Some(ruleset_contexts.chain(protection_contexts).collect())
    }
}

/// Classic branch-protection requirements visible to the viewer.
#[derive(Deserialize)]
struct GitHubRefUpdateRuleStatus {
    #[serde(rename = "requiredStatusCheckContexts")]
    required_status_check_contexts: Option<Vec<Option<String>>>,
}

/// Ruleset rules that apply to the pull-request base branch.
#[derive(Deserialize)]
struct GitHubRepositoryRuleConnection {
    nodes: Vec<GitHubRepositoryRuleNode>,
    #[serde(rename = "totalCount")]
    total_count: usize,
}

/// One ruleset rule; only required-status-check parameters are selected.
#[derive(Deserialize)]
struct GitHubRepositoryRuleNode {
    parameters: Option<GitHubRepositoryRuleParameters>,
}

/// Selected ruleset rule parameters.
#[derive(Deserialize)]
struct GitHubRepositoryRuleParameters {
    #[serde(default, rename = "requiredStatusChecks")]
    required_status_checks: Vec<GitHubRequiredStatusCheck>,
}

/// One status check a ruleset requires before merging.
#[derive(Deserialize)]
struct GitHubRequiredStatusCheck {
    context: String,
}

/// First page of review-thread resolution states for readiness checks.
#[derive(Deserialize)]
struct GitHubReviewThreadStatusConnection {
    nodes: Vec<GitHubReviewThreadStatusNode>,
    #[serde(rename = "totalCount")]
    total_count: usize,
}

/// Resolution state of one review thread.
#[derive(Deserialize)]
struct GitHubReviewThreadStatusNode {
    #[serde(rename = "isResolved")]
    is_resolved: bool,
}

/// GitHub pull-request title/body payload returned by `gh pr view --json`.
#[derive(Deserialize)]
struct GitHubMetadataResponse {
    #[serde(default)]
    body: String,
    title: String,
}

#[cfg(test)]
#[path = "github_test.rs"]
mod tests;
