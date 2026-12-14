//! GitLab review-request adapter routed through the `glab` CLI.

use std::sync::Arc;

use serde::Deserialize;
use url::{Url, form_urlencoded};

use super::{
    CreateReviewRequestInput, ForgeCommand, ForgeCommandRunner, ForgeFuture, ForgeKind,
    ForgeRemote, MergeReviewRequestInput, ReviewCheckFailure, ReviewCheckHold,
    ReviewCheckHoldReason, ReviewComment, ReviewCommentAnchorSide, ReviewCommentSnapshot,
    ReviewCommentThread, ReviewRequestAdapter, ReviewRequestAttention, ReviewRequestError,
    ReviewRequestHead, ReviewRequestMergeOutcome, ReviewRequestMetadata, ReviewRequestMetadataEdit,
    ReviewRequestOperations, ReviewRequestState, ReviewRequestSummary,
    SyncReviewRequestMetadataConfig, UpdateReviewRequestInput, is_branch_name, is_full_object_id,
    is_gitlab_host, map_parse_error, normalize_provider_label, parse_remote_url,
    status_summary_parts, strip_port,
};

/// Lowest GitLab project access level trusted to request changes: Developer.
const TRUSTED_ACCESS_LEVEL: u32 = 30;
/// Outcome label reported for failed pipelines and jobs.
const FAILED_CHECK_OUTCOME: &str = "Failed";

#[path = "gitlab_review_target.rs"]
mod review_target;
#[path = "gitlab_versions.rs"]
mod versions;

pub(crate) use versions::VerifiedHosts;

/// GitLab merge-request adapter that normalizes `glab` command output.
#[derive(Clone)]
pub(crate) struct GitLabReviewRequestAdapter {
    operations: ReviewRequestOperations,
    verified_hosts: VerifiedHosts,
}

impl GitLabReviewRequestAdapter {
    /// Builds one GitLab adapter from a forge command runner, with no host
    /// checked for node calls yet.
    pub(crate) fn new(command_runner: Arc<dyn ForgeCommandRunner>) -> Self {
        Self {
            operations: ReviewRequestOperations::new(command_runner),
            verified_hosts: VerifiedHosts::default(),
        }
    }

    /// Shares `verified_hosts` with this adapter, so the answer of a version
    /// check outlives it.
    pub(crate) fn with_verified_hosts(mut self, verified_hosts: VerifiedHosts) -> Self {
        self.verified_hosts = verified_hosts;

        self
    }

    /// Returns normalized GitLab remote metadata when `repo_url` is supported.
    pub(crate) fn detect_remote(repo_url: &str) -> Option<ForgeRemote> {
        let parsed_remote = parse_remote_url(repo_url)?;
        if !is_gitlab_host(strip_port(&parsed_remote.host)) {
            return None;
        }

        Some(parsed_remote.into_forge_remote(ForgeKind::GitLab))
    }

    /// Builds the `glab auth status` command for one GitLab host.
    fn auth_status_command(remote: &ForgeRemote) -> ForgeCommand {
        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "auth".to_string(),
                "status".to_string(),
                "--hostname".to_string(),
                remote.host.clone(),
            ],
        )
    }

    /// Builds one base `glab` command with deterministic color settings and
    /// the remote's host. Every caller names the repository itself, by
    /// `--repo` or an API path, so the command needs no repository around
    /// it: the runner starts it in a neutral directory.
    fn gitlab_command(
        remote: &ForgeRemote,
        executable: &'static str,
        arguments: Vec<String>,
    ) -> ForgeCommand {
        ForgeCommand::new(executable, arguments)
            .with_environment("CLICOLOR", "0")
            .with_environment("NO_COLOR", "1")
            .with_environment("GITLAB_HOST", remote.host.clone())
    }

    /// Builds the `glab mr list` command for open merge requests matching
    /// `source_branch`.
    fn lookup_command(remote: &ForgeRemote, source_branch: &str) -> ForgeCommand {
        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "mr".to_string(),
                "list".to_string(),
                "--repo".to_string(),
                remote.web_url.clone(),
                "--source-branch".to_string(),
                source_branch.to_string(),
                "--order".to_string(),
                "created_at".to_string(),
                "--sort".to_string(),
                "desc".to_string(),
                "--per-page".to_string(),
                "1".to_string(),
                "--output".to_string(),
                "json".to_string(),
            ],
        )
    }

    /// Builds the `glab api` command listing one page of the merge requests
    /// created last whose source branch is `source_branch`, in any state. The
    /// answer also lists forks' merge requests into this project; the parser
    /// drops them.
    fn lookup_all_command(remote: &ForgeRemote, source_branch: &str) -> ForgeCommand {
        let branch = form_urlencoded::byte_serialize(source_branch.as_bytes()).collect::<String>();

        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                remote.host.clone(),
                format!(
                    "/projects/{}/merge_requests?source_branch={branch}&state=all&\
                     order_by=created_at&sort=desc&per_page={LIST_PAGE_SIZE}",
                    Self::encoded_project_path(remote)
                ),
            ],
        )
    }

    /// Builds the `glab api` command reading merge request `iid`.
    fn head_command(remote: &ForgeRemote, iid: &str) -> ForgeCommand {
        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                remote.host.clone(),
                format!(
                    "/projects/{}/merge_requests/{iid}",
                    Self::encoded_project_path(remote)
                ),
            ],
        )
    }

    /// Parses a list of merge requests into the heads of those whose source
    /// project is the target project, dropping a fork's entry before it is
    /// read further.
    fn parse_review_request_heads(
        stdout: &str,
        remote: &ForgeRemote,
    ) -> Result<Vec<ReviewRequestHead>, String> {
        let entries: Vec<serde_json::Value> = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitLab merge-request list response: {error}"))?;

        let listed = entries.len();
        let mut heads = Vec::new();
        for entry in entries {
            if GitLabMergeRequestHeadResponse::is_own_project(&entry)? {
                heads.push(GitLabMergeRequestHeadResponse::read(entry)?.into_head(remote)?);
            }
        }
        // GitLab filters by branch name only, so other projects' merge
        // requests share the page: a full page that held some can hide an
        // own one past it.
        if listed == LIST_PAGE_SIZE && heads.len() < listed {
            return Err(
                "GitLab listed a full page in which forks' merge requests share this branch name, \
                 so the project's own ones cannot be told apart"
                    .to_string(),
            );
        }
        heads.truncate(LISTED_MERGE_REQUESTS);

        Ok(heads)
    }

    /// Parses one merge request into its head, refusing an answer about
    /// another merge request than `iid` or one from another project.
    fn parse_review_request_head(
        stdout: &str,
        remote: &ForgeRemote,
        iid: &str,
    ) -> Result<ReviewRequestHead, String> {
        let entry: serde_json::Value = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitLab merge-request response: {error}"))?;
        let is_own = GitLabMergeRequestHeadResponse::is_own_project(&entry)?;
        let merge_request = GitLabMergeRequestHeadResponse::read(entry)?;
        if merge_request.iid.to_string() != iid {
            return Err(format!(
                "GitLab answered for merge request !{} instead of !{iid}",
                merge_request.iid
            ));
        }
        if !is_own {
            return Err(format!(
                "GitLab merge request !{iid} comes from another project"
            ));
        }

        merge_request.into_head(remote)
    }

    /// Parses one optional display id from a GitLab merge-request lookup
    /// response.
    fn parse_lookup_display_id(stdout: &str) -> Result<Option<String>, String> {
        let merge_requests: Vec<GitLabLookupResponse> = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitLab merge-request lookup response: {error}"))?;

        Ok(merge_requests
            .first()
            .map(|merge_request| format!("!{}", merge_request.iid)))
    }

    /// Builds the `glab mr create` command for `input`.
    ///
    /// GitLab merge requests default to draft so session-published review
    /// requests do not appear ready for merge before the user chooses to
    /// mark them ready.
    ///
    /// A graph node's merge request keeps its source branch when it merges,
    /// whatever the project's setting, because other nodes' merge requests
    /// may still be built on that branch.
    fn create_command(remote: &ForgeRemote, input: &CreateReviewRequestInput) -> ForgeCommand {
        let mut arguments = vec![
            "mr".to_string(),
            "create".to_string(),
            "--repo".to_string(),
            remote.web_url.clone(),
            "--draft".to_string(),
            "--source-branch".to_string(),
            input.source_branch.clone(),
            "--target-branch".to_string(),
            input.target_branch.clone(),
            "--title".to_string(),
            input.title.clone(),
            "--description".to_string(),
            input.body.clone().unwrap_or_default(),
            "--yes".to_string(),
        ];
        if input.for_graph_node {
            arguments.push("--remove-source-branch=false".to_string());
        }

        Self::gitlab_command(remote, "glab", arguments)
    }

    /// Parses one merge-request display id from `glab mr create` stdout.
    fn parse_create_display_id(stdout: &str) -> Result<String, String> {
        let created_url = stdout
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .ok_or_else(|| "missing GitLab merge-request URL in create response".to_string())?;
        let created_url = Url::parse(created_url).map_err(|error| {
            format!("invalid GitLab merge-request create response URL: {error}")
        })?;
        let path_segments = created_url
            .path_segments()
            .ok_or_else(|| "invalid GitLab merge-request create response URL path".to_string())?
            .collect::<Vec<_>>();
        let merge_request_index = path_segments
            .iter()
            .rposition(|segment| *segment == "merge_requests")
            .ok_or_else(|| {
                "missing merge request path segment in create response URL".to_string()
            })?;
        let merge_request_iid = path_segments
            .get(merge_request_index + 1)
            .ok_or_else(|| "missing merge request iid in create response URL".to_string())?;
        let display_id = format!("!{merge_request_iid}");
        Self::parse_display_id_value(&display_id)?;

        Ok(display_id)
    }

    /// Validates one GitLab merge-request display id and returns its numeric
    /// value.
    fn parse_display_id_value(display_id: &str) -> Result<String, String> {
        let trimmed = display_id.trim().trim_start_matches('!');
        if trimmed.is_empty() || !trimmed.chars().all(|character| character.is_ascii_digit()) {
            return Err(format!(
                "invalid GitLab merge-request display id: `{display_id}`"
            ));
        }

        Ok(trimmed.to_string())
    }

    /// Parses one GitLab merge-request display id into the numeric argument for
    /// `glab`.
    pub(crate) fn parse_display_id(display_id: &str) -> Result<String, ReviewRequestError> {
        Self::parse_display_id_value(display_id).map_err(|message| {
            ReviewRequestError::OperationFailed {
                forge_kind: ForgeKind::GitLab,
                message,
            }
        })
    }

    /// Builds the `glab mr view` command for one merge-request IID.
    fn view_command(remote: &ForgeRemote, merge_request_iid: &str) -> ForgeCommand {
        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "mr".to_string(),
                "view".to_string(),
                merge_request_iid.to_string(),
                "--repo".to_string(),
                remote.web_url.clone(),
                "--output".to_string(),
                "json".to_string(),
            ],
        )
    }

    /// Parses one merge-request summary from a `glab mr view --output json`
    /// response.
    fn parse_view_response(stdout: &str) -> Result<ReviewRequestSummary, String> {
        let merge_request: GitLabViewResponse = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitLab merge-request view response: {error}"))?;
        let state = merge_request.review_request_state();
        let status_summary = merge_request.status_summary();

        Ok(ReviewRequestSummary {
            display_id: format!("!{}", merge_request.iid),
            forge_kind: ForgeKind::GitLab,
            source_branch: merge_request.source_branch,
            state,
            status_summary,
            target_branch: merge_request.target_branch,
            title: merge_request.title,
            web_url: merge_request.web_url,
        })
    }

    /// Parses head-commit, conflict, and head-pipeline facts from a `glab mr
    /// view --output json` response.
    fn parse_attention_response(stdout: &str) -> Result<GitLabAttentionResponse, String> {
        let merge_request: GitLabAttentionResponse = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitLab merge-request attention response: {error}"))?;
        if merge_request.sha.is_empty() {
            return Err(
                "GitLab merge-request attention response is missing a head commit".to_string(),
            );
        }

        Ok(merge_request)
    }

    /// Builds the `glab api` request for every failed job of one pipeline.
    ///
    /// `--paginate` merges all pages into one JSON array, so a pipeline with
    /// more failed jobs than one page still reports each of them.
    fn failed_pipeline_jobs_command(remote: &ForgeRemote, pipeline_id: u64) -> ForgeCommand {
        let encoded_project_path = Self::encoded_project_path(remote);

        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                remote.host.clone(),
                "--paginate".to_string(),
                format!(
                    "/projects/{encoded_project_path}/pipelines/{pipeline_id}/jobs?scope[]=failed&\
                     per_page=100"
                ),
            ],
        )
    }

    /// Returns the URL-encoded `<namespace>/<project>` path used by API
    /// endpoints.
    fn encoded_project_path(remote: &ForgeRemote) -> String {
        form_urlencoded::byte_serialize(remote.project_path().as_bytes()).collect()
    }

    /// Parses the failed jobs that block pipeline `pipeline_id`. Jobs allowed
    /// to fail are omitted. Each job is rerun by retrying its pipeline.
    fn parse_failed_pipeline_jobs_response(
        stdout: &str,
        pipeline_id: u64,
    ) -> Result<Vec<ReviewCheckFailure>, String> {
        let jobs: Vec<GitLabPipelineJob> = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitLab pipeline jobs response: {error}"))?;

        Ok(jobs
            .into_iter()
            .filter(|job| !job.allow_failure)
            .map(|job| ReviewCheckFailure {
                name: job.name,
                outcome: FAILED_CHECK_OUTCOME.to_string(),
                rerun_id: Some(pipeline_id.to_string()),
                web_url: job.web_url,
            })
            .collect())
    }

    /// Builds the `glab api` lookup for the project membership of `user_id`,
    /// including inherited and invited members.
    ///
    /// Filtering by user id matches exactly, so the response never depends on
    /// how many other members share a similar name.
    fn project_member_command(remote: &ForgeRemote, user_id: u64) -> ForgeCommand {
        let encoded_project_path = Self::encoded_project_path(remote);

        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                remote.host.clone(),
                format!("/projects/{encoded_project_path}/members/all?user_ids[]={user_id}"),
            ],
        )
    }

    /// Returns whether the member lookup lists `user_id` with at least
    /// Developer access. Entries for any other user are ignored.
    fn parse_project_member_response(stdout: &str, user_id: u64) -> Result<bool, String> {
        let members: Vec<GitLabProjectMember> = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitLab project members response: {error}"))?;

        Ok(members
            .iter()
            .any(|member| member.id == user_id && member.access_level >= TRUSTED_ACCESS_LEVEL))
    }

    /// Parses the unresolved inline discussions still awaiting a response,
    /// keeping their notes for author-trust evaluation.
    fn parse_attention_candidates(
        stdout: &str,
        current_user_id: u64,
    ) -> Result<Vec<GitLabAttentionCandidate>, String> {
        let discussions: Vec<GitLabDiscussion> = serde_json::from_str(stdout).map_err(|error| {
            format!("invalid GitLab merge-request discussions response: {error}")
        })?;

        Ok(discussions
            .into_iter()
            .filter_map(|discussion| {
                let notes = discussion
                    .notes
                    .into_iter()
                    .filter(|note| !note.system)
                    .collect::<Vec<_>>();
                let thread = Self::review_comment_thread_from_discussion(
                    &discussion.id,
                    &notes,
                    current_user_id,
                )?;

                thread
                    .is_actionable()
                    .then_some(GitLabAttentionCandidate { notes, thread })
            })
            .collect())
    }

    /// Returns the distinct user ids, in first-seen order, of candidate note
    /// authors other than the authenticated user.
    fn candidate_author_ids(
        candidates: &[GitLabAttentionCandidate],
        current_user_id: u64,
    ) -> Vec<u64> {
        let mut author_ids = Vec::new();
        let note_author_ids = candidates
            .iter()
            .flat_map(|candidate| &candidate.notes)
            .filter_map(|note| note.author.id);
        for author_id in note_author_ids {
            if author_id != current_user_id && !author_ids.contains(&author_id) {
                author_ids.push(author_id);
            }
        }

        author_ids
    }

    /// Loads the authenticated user used to identify Agentty replies.
    async fn fetch_current_user(
        operations: &ReviewRequestOperations,
        remote: &ForgeRemote,
    ) -> Result<GitLabCurrentUser, ReviewRequestError> {
        let current_user_output = operations
            .run_review_command(
                remote,
                Self::current_user_command(remote),
                "fetch authenticated GitLab user",
            )
            .await?;

        map_parse_error(
            ForgeKind::GitLab,
            Self::parse_current_user_response(&current_user_output.stdout),
        )
    }

    /// Reads one merge request's head commit, conflict, and head-pipeline
    /// facts, with empty review threads.
    ///
    /// A branch or detached pipeline of an earlier commit counts as none, so
    /// its failure is not reported as current.
    async fn fetch_head_commit_checks(
        operations: &ReviewRequestOperations,
        remote: &ForgeRemote,
        merge_request_iid: &str,
    ) -> Result<ReviewRequestAttention, ReviewRequestError> {
        let view_output = operations
            .run_review_command(
                remote,
                Self::view_command(remote, merge_request_iid),
                "fetch merge-request attention",
            )
            .await?;
        let merge_request = map_parse_error(
            ForgeKind::GitLab,
            Self::parse_attention_response(&view_output.stdout),
        )?;
        let mut attention = ReviewRequestAttention {
            has_merge_conflict: merge_request.has_conflicts,
            head_commit: merge_request.sha.clone(),
            ..ReviewRequestAttention::default()
        };
        if let Some(pipeline) = merge_request
            .head_pipeline
            .as_ref()
            .filter(|pipeline| pipeline.runs_for_head_commit(&merge_request.sha))
        {
            attention.failed_checks =
                Self::fetch_failed_checks(operations, remote, pipeline).await?;
            attention.has_pending_checks = pipeline.is_pending();
            match pipeline.settled_outcome() {
                Some(GitLabSettledPipeline::Succeeded) => attention.succeeded_check_count = 1,
                Some(GitLabSettledPipeline::Skipped) => attention.has_only_skipped_checks = true,
                Some(GitLabSettledPipeline::Held(hold)) => attention.held_checks.push(hold),
                None => {}
            }
        }

        Ok(attention)
    }

    /// Loads the failures that block one head pipeline.
    ///
    /// A failed pipeline reports its failed jobs, or itself when every failed
    /// job is allowed to fail or no job is listed.
    async fn fetch_failed_checks(
        operations: &ReviewRequestOperations,
        remote: &ForgeRemote,
        pipeline: &GitLabPipeline,
    ) -> Result<Vec<ReviewCheckFailure>, ReviewRequestError> {
        if pipeline.status != "failed" {
            return Ok(Vec::new());
        }

        let jobs_output = operations
            .run_review_command(
                remote,
                Self::failed_pipeline_jobs_command(remote, pipeline.id),
                "fetch failed pipeline jobs",
            )
            .await?;
        let mut failed_checks = map_parse_error(
            ForgeKind::GitLab,
            Self::parse_failed_pipeline_jobs_response(&jobs_output.stdout, pipeline.id),
        )?;
        if failed_checks.is_empty() {
            failed_checks.push(ReviewCheckFailure {
                name: format!("pipeline #{}", pipeline.id),
                outcome: FAILED_CHECK_OUTCOME.to_string(),
                rerun_id: Some(pipeline.id.to_string()),
                web_url: pipeline.web_url.clone(),
            });
        }

        Ok(failed_checks)
    }

    /// Loads the inline discussions awaiting a response from trusted authors,
    /// looking up each distinct note author's project membership once.
    /// Authors whose username is listed in `trusted_bots` are trusted too.
    async fn fetch_trusted_review_threads(
        operations: &ReviewRequestOperations,
        remote: &ForgeRemote,
        merge_request_iid: &str,
        trusted_bots: &[String],
    ) -> Result<Vec<ReviewCommentThread>, ReviewRequestError> {
        let current_user = Self::fetch_current_user(operations, remote).await?;
        let discussions_output = operations
            .run_review_command(
                remote,
                Self::discussions_command(remote, merge_request_iid),
                "fetch merge-request discussions",
            )
            .await?;
        let candidates = map_parse_error(
            ForgeKind::GitLab,
            Self::parse_attention_candidates(&discussions_output.stdout, current_user.id),
        )?;
        let mut trusted_author_ids = Vec::new();
        for author_id in Self::candidate_author_ids(&candidates, current_user.id) {
            let member_output = operations
                .run_review_command(
                    remote,
                    Self::project_member_command(remote, author_id),
                    "look up merge-request comment author",
                )
                .await?;
            if map_parse_error(
                ForgeKind::GitLab,
                Self::parse_project_member_response(&member_output.stdout, author_id),
            )? {
                trusted_author_ids.push(author_id);
            }
        }

        Ok(candidates
            .into_iter()
            .filter_map(|candidate| {
                candidate.into_trusted_thread(current_user.id, &trusted_author_ids, trusted_bots)
            })
            .collect())
    }

    /// Builds GitLab-specific metadata view and edit configuration.
    fn metadata_sync_config() -> SyncReviewRequestMetadataConfig {
        SyncReviewRequestMetadataConfig {
            edit_metadata_command: Self::update_metadata_command,
            edit_operation: "update merge-request metadata",
            parse_display_id: Self::parse_display_id,
            parse_metadata_response: Self::parse_metadata_response,
            view_metadata_command: Self::view_command,
            view_operation: "view merge-request metadata",
        }
    }

    /// Builds the `glab mr update` command for updating one merge-request
    /// title/description.
    fn update_metadata_command(
        remote: &ForgeRemote,
        merge_request_iid: &str,
        edit: &ReviewRequestMetadataEdit,
    ) -> ForgeCommand {
        let mut arguments = vec![
            "mr".to_string(),
            "update".to_string(),
            merge_request_iid.to_string(),
            "--repo".to_string(),
            remote.web_url.clone(),
        ];
        if let Some(title) = edit.title.as_ref() {
            arguments.extend(["--title".to_string(), title.clone()]);
        }
        if let Some(body) = edit.body.as_ref() {
            arguments.extend(["--description".to_string(), body.clone()]);
        }
        arguments.push("--yes".to_string());

        Self::gitlab_command(remote, "glab", arguments)
    }

    /// Parses current merge-request title/description metadata from `glab mr
    /// view` JSON.
    fn parse_metadata_response(stdout: &str) -> Result<ReviewRequestMetadata, String> {
        let metadata: GitLabMetadataResponse = serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitLab merge-request metadata response: {error}"))?;

        Ok(ReviewRequestMetadata {
            body: metadata.description,
            title: metadata.title,
        })
    }

    /// Builds the GitLab API request for the authenticated user identity.
    fn current_user_command(remote: &ForgeRemote) -> ForgeCommand {
        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                remote.host.clone(),
                "/user".to_string(),
            ],
        )
    }

    /// Parses the authenticated GitLab user required to identify Agentty
    /// replies.
    fn parse_current_user_response(stdout: &str) -> Result<GitLabCurrentUser, String> {
        serde_json::from_str(stdout)
            .map_err(|error| format!("invalid GitLab current-user response: {error}"))
    }

    /// Builds the `glab api` command for merge-request discussions.
    fn discussions_command(remote: &ForgeRemote, merge_request_iid: &str) -> ForgeCommand {
        let encoded_project_path = Self::encoded_project_path(remote);
        let endpoint = format!(
            "/projects/{encoded_project_path}/merge_requests/{merge_request_iid}/discussions?\
             per_page=100"
        );

        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                remote.host.clone(),
                "--paginate".to_string(),
                endpoint,
            ],
        )
    }

    /// Parses merge-request discussions into inline threads and MR-level
    /// comments.
    fn parse_review_comment_snapshot_response(
        stdout: &str,
        current_user_id: u64,
    ) -> Result<ReviewCommentSnapshot, String> {
        let discussions: Vec<GitLabDiscussion> = serde_json::from_str(stdout).map_err(|error| {
            format!("invalid GitLab merge-request discussions response: {error}")
        })?;
        let mut pr_level_comments = Vec::new();
        let mut threads = Vec::new();

        for discussion in discussions {
            let mut notes = discussion
                .notes
                .into_iter()
                .filter(|note| !note.system)
                .collect::<Vec<_>>();
            if notes.is_empty() {
                continue;
            }

            if let Some(thread) =
                Self::review_comment_thread_from_discussion(&discussion.id, &notes, current_user_id)
            {
                threads.push(thread);
            } else {
                pr_level_comments.extend(
                    notes
                        .drain(..)
                        .map(|note| Self::review_comment_from_note(note, current_user_id)),
                );
            }
        }

        Ok(ReviewCommentSnapshot {
            pr_level_comments,
            threads,
        })
    }

    /// Converts one GitLab discussion into an inline thread when it carries a
    /// diff note position.
    fn review_comment_thread_from_discussion(
        discussion_id: &str,
        notes: &[GitLabDiscussionNote],
        current_user_id: u64,
    ) -> Option<ReviewCommentThread> {
        let anchor_note = notes.iter().find(|note| {
            note.note_type.as_deref() == Some("DiffNote") && note.position.as_ref().is_some()
        })?;
        let position = anchor_note.position.as_ref()?;
        let (anchor_side, path, line) = Self::gitlab_anchor_from_position(position);

        Some(ReviewCommentThread {
            anchor_side,
            comments: notes
                .iter()
                .cloned()
                .map(|note| Self::review_comment_from_note(note, current_user_id))
                .collect(),
            id: discussion_id.to_string(),
            is_outdated: None,
            is_resolved: anchor_note.resolved,
            line,
            path,
            start_line: None,
        })
    }

    /// Converts one GitLab diff-note position into Agentty's normalized anchor.
    fn gitlab_anchor_from_position(
        position: &GitLabDiscussionPosition,
    ) -> (ReviewCommentAnchorSide, String, Option<u32>) {
        if let Some(new_line) = position.new_line {
            return (
                ReviewCommentAnchorSide::New,
                position
                    .new_path
                    .clone()
                    .or_else(|| position.old_path.clone())
                    .unwrap_or_default(),
                Some(new_line),
            );
        }

        if let Some(old_line) = position.old_line {
            return (
                ReviewCommentAnchorSide::Old,
                position
                    .old_path
                    .clone()
                    .or_else(|| position.new_path.clone())
                    .unwrap_or_default(),
                Some(old_line),
            );
        }

        (
            ReviewCommentAnchorSide::File,
            position
                .new_path
                .clone()
                .or_else(|| position.old_path.clone())
                .unwrap_or_default(),
            None,
        )
    }

    /// Converts one GitLab discussion note into the forge-neutral comment
    /// shape.
    fn review_comment_from_note(note: GitLabDiscussionNote, current_user_id: u64) -> ReviewComment {
        let authored_by_current_user = note.author.id == Some(current_user_id);

        ReviewComment {
            author: note
                .author
                .username
                .or(note.author.name)
                .unwrap_or_default(),
            authored_by_current_user,
            body: note.body,
        }
    }

    /// Builds one `glab api` request that replies to a merge-request
    /// discussion.
    fn reply_to_thread_command(
        remote: &ForgeRemote,
        merge_request_iid: &str,
        thread_id: &str,
        body: &str,
    ) -> ForgeCommand {
        let endpoint =
            Self::discussion_endpoint(remote, merge_request_iid, thread_id, Some("notes"));

        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                remote.host.clone(),
                "--method".to_string(),
                "POST".to_string(),
                "--raw-field".to_string(),
                format!("body={body}"),
                endpoint,
            ],
        )
    }

    /// Returns the encoded GitLab discussion endpoint for one optional child
    /// resource.
    fn discussion_endpoint(
        remote: &ForgeRemote,
        merge_request_iid: &str,
        thread_id: &str,
        child_resource: Option<&str>,
    ) -> String {
        let encoded_project_path = Self::encoded_project_path(remote);
        let encoded_thread_id: String =
            form_urlencoded::byte_serialize(thread_id.as_bytes()).collect();
        let mut endpoint = format!(
            "/projects/{encoded_project_path}/merge_requests/{merge_request_iid}/discussions/\
             {encoded_thread_id}"
        );
        if let Some(child_resource) = child_resource {
            endpoint.push('/');
            endpoint.push_str(child_resource);
        }

        endpoint
    }

    /// Builds one `glab api` request that resolves a merge-request discussion.
    fn resolve_thread_command(
        remote: &ForgeRemote,
        merge_request_iid: &str,
        thread_id: &str,
    ) -> ForgeCommand {
        let endpoint = Self::discussion_endpoint(remote, merge_request_iid, thread_id, None);

        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                remote.host.clone(),
                "--method".to_string(),
                "PUT".to_string(),
                "--field".to_string(),
                "resolved=true".to_string(),
                endpoint,
            ],
        )
    }

    /// Builds one `glab api` request that retries the failed and canceled
    /// jobs of one pipeline.
    fn retry_pipeline_command(remote: &ForgeRemote, pipeline_id: &str) -> ForgeCommand {
        let encoded_project_path = Self::encoded_project_path(remote);

        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                remote.host.clone(),
                "--method".to_string(),
                "POST".to_string(),
                format!("/projects/{encoded_project_path}/pipelines/{pipeline_id}/retry"),
            ],
        )
    }
}

impl ReviewRequestAdapter for GitLabReviewRequestAdapter {
    fn ensure_authenticated(
        &self,
        remote: &ForgeRemote,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        self.operations
            .ensure_authenticated_future(remote.clone(), Self::auth_status_command)
    }

    fn ensure_node_versions(
        &self,
        remote: &ForgeRemote,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        self.ensure_supported_versions(remote)
    }

    /// Lists the merge requests of `source_branch` in any state.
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
                    "list merge requests",
                )
                .await?;

            map_parse_error(
                ForgeKind::GitLab,
                Self::parse_review_request_heads(&output.stdout, &remote),
            )
        })
    }

    /// Reads one merge request in any state.
    fn authenticated_review_request_head(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestHead, ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            let iid = Self::parse_display_id(&display_id)?;
            let output = operations
                .run_review_command(
                    &remote,
                    Self::head_command(&remote, &iid),
                    "read merge request",
                )
                .await?;

            map_parse_error(
                ForgeKind::GitLab,
                Self::parse_review_request_head(&output.stdout, &remote, &iid),
            )
        })
    }

    /// Finds one existing merge request for `source_branch`.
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
            "find merge request",
            Self::parse_lookup_display_id,
            move |remote, display_id| {
                adapter.refresh_authenticated_review_request(remote, display_id)
            },
        )
    }

    /// Creates one new draft merge request from `input`.
    fn create_authenticated_review_request(
        &self,
        remote: ForgeRemote,
        input: CreateReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>> {
        let adapter = self.clone();
        let operations = self.operations.clone();

        Box::pin(async move {
            let create_command = Self::create_command(&remote, &input);
            let output = operations
                .run_review_command(&remote, create_command, "create merge request")
                .await?;
            let display_id = map_parse_error(
                remote.forge_kind,
                Self::parse_create_display_id(&output.stdout),
            )?;

            adapter
                .refresh_authenticated_review_request(remote, display_id)
                .await
        })
    }

    /// Refreshes one existing merge request by display id.
    fn refresh_authenticated_review_request(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestSummary, ReviewRequestError>> {
        self.operations.refresh_review_request_future(
            remote,
            display_id,
            Self::parse_display_id,
            Self::view_command,
            "refresh merge request",
            Self::parse_view_response,
        )
    }

    /// Loads current merge-request title/description metadata.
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

    /// Checks current merge-request metadata and updates fields that still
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

    /// Fetches merge-request discussions through GitLab's REST API and
    /// normalizes diff notes plus review-request-wide notes for session
    /// review-comment views.
    fn fetch_authenticated_review_comment_snapshot(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewCommentSnapshot, ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            let merge_request_iid = Self::parse_display_id(&display_id)?;
            let current_user = Self::fetch_current_user(&operations, &remote).await?;
            let discussions_output = operations
                .run_review_command(
                    &remote,
                    Self::discussions_command(&remote, &merge_request_iid),
                    "fetch merge-request discussions",
                )
                .await?;

            map_parse_error(
                ForgeKind::GitLab,
                Self::parse_review_comment_snapshot_response(
                    &discussions_output.stdout,
                    current_user.id,
                ),
            )
        })
    }

    /// Fetches head-commit, conflict, and head-pipeline facts from one merge
    /// request view and the failed jobs of a failed pipeline, without the
    /// current user, discussion, or member lookups.
    fn fetch_authenticated_review_request_checks(
        &self,
        remote: ForgeRemote,
        display_id: String,
    ) -> ForgeFuture<Result<ReviewRequestAttention, ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            let merge_request_iid = Self::parse_display_id(&display_id)?;

            Self::fetch_head_commit_checks(&operations, &remote, &merge_request_iid).await
        })
    }

    /// Fetches head-commit, conflict, and head-pipeline facts from the merge
    /// request, the failed jobs of a failed pipeline, and the discussions
    /// awaiting a response from trusted project members and trusted bots.
    /// Pipeline jobs have no reporting bot, so every failed job is reported.
    fn fetch_authenticated_review_request_attention(
        &self,
        remote: ForgeRemote,
        display_id: String,
        trusted_bots: Vec<String>,
    ) -> ForgeFuture<Result<ReviewRequestAttention, ReviewRequestError>> {
        let operations = self.operations.clone();

        Box::pin(async move {
            let merge_request_iid = Self::parse_display_id(&display_id)?;
            let mut attention =
                Self::fetch_head_commit_checks(&operations, &remote, &merge_request_iid).await?;
            attention.review_threads = Self::fetch_trusted_review_threads(
                &operations,
                &remote,
                &merge_request_iid,
                &trusted_bots,
            )
            .await?;

            Ok(attention)
        })
    }

    /// Refuses every merge: Agentty merges only GitHub pull requests.
    fn merge_authenticated_review_request(
        &self,
        _remote: ForgeRemote,
        _input: MergeReviewRequestInput,
    ) -> ForgeFuture<Result<ReviewRequestMergeOutcome, ReviewRequestError>> {
        Box::pin(async {
            Ok(ReviewRequestMergeOutcome::Refused {
                reason: "Agentty merges only GitHub pull requests".to_string(),
            })
        })
    }

    /// Retries the failed jobs of each pipeline.
    fn rerun_authenticated_failed_checks(
        &self,
        remote: ForgeRemote,
        rerun_ids: Vec<String>,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        self.operations.rerun_failed_checks_future(
            remote,
            rerun_ids,
            Self::retry_pipeline_command,
            "retry failed pipeline jobs",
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
            let merge_request_iid = Self::parse_display_id(&display_id)?;
            operations
                .run_review_command(
                    &remote,
                    Self::reply_to_thread_command(&remote, &merge_request_iid, &thread_id, &body),
                    "reply to merge-request discussion",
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
            let merge_request_iid = Self::parse_display_id(&display_id)?;
            operations
                .run_review_command(
                    &remote,
                    Self::resolve_thread_command(&remote, &merge_request_iid, &thread_id),
                    "resolve merge-request discussion",
                )
                .await?;

            Ok(())
        })
    }
}

/// Merge requests one GitLab list page asks for, its maximum.
const LIST_PAGE_SIZE: usize = 100;

/// Merge requests of the project's own a list keeps, the newest.
const LISTED_MERGE_REQUESTS: usize = 30;

/// The fields of a REST merge request that [`ReviewRequestHead`] reads;
/// only `merged_at` may be absent.
#[derive(Deserialize)]
struct GitLabMergeRequestHeadResponse {
    draft: bool,
    iid: u64,
    merged_at: Option<String>,
    sha: String,
    state: String,
    target_branch: String,
    title: String,
}

impl GitLabMergeRequestHeadResponse {
    /// Whether `entry` is a merge request of the project's own: an object
    /// whose `target_project_id` is an integer and whose `source_project_id`
    /// equals it. A null or other source project is a fork's.
    ///
    /// # Errors
    /// Returns an error for an entry that is no object, or whose
    /// `target_project_id` is not an integer or whose `source_project_id` is
    /// neither an integer nor null.
    fn is_own_project(entry: &serde_json::Value) -> Result<bool, String> {
        let malformed = || "invalid GitLab merge-request response: no project ids".to_string();
        let entry = entry.as_object().ok_or_else(malformed)?;
        let target = entry
            .get("target_project_id")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(malformed)?;
        match entry.get("source_project_id") {
            Some(serde_json::Value::Null) => Ok(false),
            Some(source) => source
                .as_u64()
                .map(|source| source == target)
                .ok_or_else(malformed),
            None => Err(malformed()),
        }
    }

    /// Reads one answer strictly: a missing or null required field fails,
    /// naming the merge request when its `iid` is readable.
    fn read(entry: serde_json::Value) -> Result<Self, String> {
        let iid = entry.get("iid").and_then(serde_json::Value::as_u64);
        serde_json::from_value(entry).map_err(|error| match iid {
            Some(iid) => format!("invalid GitLab merge request !{iid}: {error}"),
            None => format!("invalid GitLab merge-request response: {error}"),
        })
    }

    /// Normalizes the merge request, composing its address from `remote`
    /// and its iid.
    fn into_head(self, remote: &ForgeRemote) -> Result<ReviewRequestHead, String> {
        let iid = self.iid;
        let refused = |what: &str| format!("GitLab merge request !{iid} {what}");
        if !is_full_object_id(&self.sha) {
            return Err(refused("names no full head commit"));
        }
        if !is_branch_name(&self.target_branch) {
            return Err(refused("names a target branch Agentty does not use"));
        }
        // `locked` holds only while a merge runs, so it is still open.
        let state = match (self.state.as_str(), self.merged_at.is_some()) {
            ("merged", _) | ("closed", true) => ReviewRequestState::Merged,
            ("opened" | "locked", _) => ReviewRequestState::Open,
            ("closed", false) => ReviewRequestState::Closed,
            _ => return Err(refused("has an unknown state")),
        };

        Ok(ReviewRequestHead {
            display_id: format!("!{iid}"),
            head_commit: self.sha,
            is_draft: self.draft,
            state,
            target_branch: self.target_branch,
            title: self.title,
            web_url: remote.review_request_number_url(iid),
        })
    }
}

/// Minimal GitLab list payload used to find an existing merge request.
#[derive(Deserialize)]
struct GitLabLookupResponse {
    iid: u64,
}

/// GitLab merge-request JSON payload returned by `glab mr view --output json`.
#[derive(Deserialize)]
struct GitLabViewResponse {
    #[serde(rename = "detailed_merge_status")]
    detailed_merge_status: Option<String>,
    #[serde(default)]
    draft: bool,
    iid: u64,
    #[serde(rename = "merge_status")]
    merge_status: Option<String>,
    #[serde(rename = "merged_at")]
    merged_at: Option<String>,
    #[serde(rename = "source_branch")]
    source_branch: String,
    state: String,
    #[serde(rename = "target_branch")]
    target_branch: String,
    title: String,
    #[serde(rename = "web_url")]
    web_url: String,
}

impl GitLabViewResponse {
    /// Maps GitLab state fields into the normalized review-request state.
    fn review_request_state(&self) -> ReviewRequestState {
        if self.merged_at.is_some() || self.state.eq_ignore_ascii_case("merged") {
            return ReviewRequestState::Merged;
        }

        // `locked` holds only while a merge runs, so it is still open.
        if self.state == "closed" {
            return ReviewRequestState::Closed;
        }

        ReviewRequestState::Open
    }

    /// Formats the provider-specific status summary for the UI.
    fn status_summary(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.draft {
            parts.push("Draft".to_string());
        }

        if let Some(merge_summary) = Self::merge_status_summary(
            self.merge_status.as_deref(),
            self.detailed_merge_status.as_deref(),
        ) {
            parts.push(merge_summary);
        }

        status_summary_parts(&parts)
    }

    /// Formats one GitLab merge-status label for the UI.
    fn merge_status_summary(
        merge_status: Option<&str>,
        detailed_merge_status: Option<&str>,
    ) -> Option<String> {
        let status = detailed_merge_status.or(merge_status)?;

        match status {
            "can_be_merged" | "mergeable" => Some("Mergeable".to_string()),
            "cannot_be_merged" => Some("Conflicts".to_string()),
            "cannot_be_merged_recheck" | "checking" | "unchecked" => Some("Checking".to_string()),
            "ci_still_running" | "commits_status" => Some("Checks pending".to_string()),
            "ci_must_pass" => Some("Checks required".to_string()),
            "discussions_not_resolved" => Some("Discussions unresolved".to_string()),
            "draft_status" | "not_open" => None,
            other => Some(normalize_provider_label(other)),
        }
    }
}

/// Head-commit, conflict, and head-pipeline facts from the merge-request JSON
/// returned by `glab mr view --output json`.
#[derive(Deserialize)]
struct GitLabAttentionResponse {
    #[serde(default)]
    has_conflicts: bool,
    head_pipeline: Option<GitLabPipeline>,
    #[serde(default)]
    sha: String,
}

/// Head pipeline of a merge request, as `glab mr view --output json` reports
/// it.
#[derive(Deserialize)]
struct GitLabPipeline {
    id: u64,
    #[serde(default, rename = "ref")]
    git_ref: Option<String>,
    #[serde(default)]
    sha: Option<String>,
    status: String,
    web_url: Option<String>,
}

impl GitLabPipeline {
    /// Returns whether the pipeline reports on `head_commit`.
    ///
    /// A pipeline without a commit counts. Merged results and merge train
    /// pipelines, on `refs/merge-requests/<iid>/merge` or `/train`, run on a
    /// commit GitLab builds from the merge request, so their commit never
    /// matches and they count too. Any other pipeline, a branch pipeline or a
    /// detached one on `/head`, counts only on `head_commit`.
    fn runs_for_head_commit(&self, head_commit: &str) -> bool {
        let Some(sha) = self.sha.as_deref() else {
            return true;
        };

        sha == head_commit || self.runs_on_merged_result()
    }

    /// Returns whether the pipeline runs on a merge request's merged results
    /// or merge train ref, never a branch whose name ends the same way.
    fn runs_on_merged_result(&self) -> bool {
        self.git_ref.as_deref().is_some_and(|git_ref| {
            git_ref.starts_with("refs/merge-requests/")
                && (git_ref.ends_with("/merge") || git_ref.ends_with("/train"))
        })
    }

    /// Returns how this finished pipeline counts toward a green merge
    /// request, or `None` when it is pending, failed, or no pipeline applies.
    ///
    /// `success` succeeded and `skipped` ran no job. `canceled` is held as
    /// cancelled. `manual`, which waits for a person to start a job, and any
    /// status this adapter does not know are held for a person, never green.
    ///
    /// Seen with `glab` 1.133.0 on GitLab 19.7.0-pre on 2026-12-04: a pipeline
    /// with an optional manual job ends `success` while the job reads
    /// `manual`, and a finished pipeline that is canceled stays `success`.
    fn settled_outcome(&self) -> Option<GitLabSettledPipeline> {
        let reason = match self.status.as_str() {
            "success" => return Some(GitLabSettledPipeline::Succeeded),
            "skipped" => return Some(GitLabSettledPipeline::Skipped),
            "failed" => return None,
            "canceled" => ReviewCheckHoldReason::Cancelled,
            _ if self.is_pending() => return None,
            _ => ReviewCheckHoldReason::WaitsForPerson,
        };

        Some(GitLabSettledPipeline::Held(ReviewCheckHold {
            name: format!("pipeline #{}", self.id),
            reason,
            web_url: self.web_url.clone().filter(|web_url| !web_url.is_empty()),
        }))
    }

    /// Returns whether the pipeline has not reached a final status yet.
    ///
    /// Seen with `glab` 1.133.0 on GitLab 19.7.0-pre on 2026-12-04: a running
    /// pipeline that is canceled reads `canceling`, then `canceled`.
    fn is_pending(&self) -> bool {
        matches!(
            self.status.as_str(),
            "canceling"
                | "created"
                | "waiting_for_resource"
                | "preparing"
                | "waiting_for_callback"
                | "pending"
                | "running"
                | "scheduled"
        )
    }
}

/// How one finished head pipeline counts toward a green merge request.
enum GitLabSettledPipeline {
    /// The pipeline succeeded.
    Succeeded,
    /// The pipeline ran no job. Seen with `glab` 1.133.0 on GitLab 19.7.0-pre
    /// on 2026-12-04: GitLab lists such a pipeline, with status `skipped` and
    /// source `push` or `merge_request_event`, for `[skip ci]` or `[ci skip]`
    /// in any case, on the first or a later line of a commit message or in a
    /// merge request title, and for the push option `ci.skip`.
    Skipped,
    /// The pipeline was canceled or waits for a person.
    Held(ReviewCheckHold),
}

/// One job returned by the pipeline jobs API.
#[derive(Deserialize)]
struct GitLabPipelineJob {
    #[serde(default)]
    allow_failure: bool,
    name: String,
    web_url: Option<String>,
}

/// One project member returned by the members API.
#[derive(Deserialize)]
struct GitLabProjectMember {
    access_level: u32,
    id: u64,
}

/// One unresolved inline discussion awaiting a response, paired with the
/// notes its normalized thread was built from.
struct GitLabAttentionCandidate {
    notes: Vec<GitLabDiscussionNote>,
    thread: ReviewCommentThread,
}

impl GitLabAttentionCandidate {
    /// Returns the thread with only the comments of the authenticated user,
    /// trusted members, and trusted bots when the latest of them still awaits
    /// a response.
    ///
    /// Untrusted notes are dropped before the thread is evaluated, so they
    /// can neither request work nor hide a trusted request.
    fn into_trusted_thread(
        self,
        current_user_id: u64,
        trusted_author_ids: &[u64],
        trusted_bots: &[String],
    ) -> Option<ReviewCommentThread> {
        let trusted_notes = self
            .notes
            .iter()
            .map(|note| {
                note.author.id.is_some_and(|author_id| {
                    author_id == current_user_id || trusted_author_ids.contains(&author_id)
                }) || note
                    .author
                    .username
                    .as_ref()
                    .is_some_and(|username| trusted_bots.contains(username))
            })
            .collect::<Vec<_>>();
        let mut thread = self.thread;
        thread.comments = std::mem::take(&mut thread.comments)
            .into_iter()
            .zip(trusted_notes)
            .filter_map(|(comment, is_trusted)| is_trusted.then_some(comment))
            .collect();

        (!thread.comments.is_empty() && thread.is_actionable()).then_some(thread)
    }
}

/// GitLab merge-request title/description payload returned by
/// `glab mr view --output json`.
#[derive(Deserialize)]
struct GitLabMetadataResponse {
    #[serde(default)]
    description: String,
    title: String,
}

/// Authenticated GitLab user returned by `GET /user`.
#[derive(Deserialize)]
struct GitLabCurrentUser {
    id: u64,
}

/// GitLab merge-request discussion returned by the discussions API.
#[derive(Clone, Deserialize)]
struct GitLabDiscussion {
    id: String,
    notes: Vec<GitLabDiscussionNote>,
}

/// One GitLab discussion note, optionally carrying a diff position.
#[derive(Clone, Deserialize)]
struct GitLabDiscussionNote {
    author: GitLabDiscussionAuthor,
    body: String,
    #[serde(rename = "type")]
    note_type: Option<String>,
    position: Option<GitLabDiscussionPosition>,
    #[serde(default)]
    resolved: bool,
    #[serde(default)]
    system: bool,
}

/// Minimal GitLab note author data shown in session review-comment views.
#[derive(Clone, Deserialize)]
struct GitLabDiscussionAuthor {
    id: Option<u64>,
    name: Option<String>,
    username: Option<String>,
}

/// Minimal GitLab diff position used to anchor inline comments.
#[derive(Clone, Deserialize)]
struct GitLabDiscussionPosition {
    #[serde(rename = "new_line")]
    new_line: Option<u32>,
    #[serde(rename = "new_path")]
    new_path: Option<String>,
    #[serde(rename = "old_line")]
    old_line: Option<u32>,
    #[serde(rename = "old_path")]
    old_path: Option<String>,
}

#[cfg(test)]
#[path = "gitlab_test.rs"]
mod tests;
