//! Forge review-request adapters, normalized types, and remote detection.

mod adapter_common;
mod client;
mod command;
mod forge_version;
mod github;
mod gitlab;
mod model;
mod remote;

/// Crate-wide span capture for telemetry tests.
#[cfg(test)]
#[path = "telemetry_support_test.rs"]
mod telemetry_support;

pub(crate) use adapter_common::{
    ReviewRequestMetadataEdit, ReviewRequestOperations, SyncReviewRequestMetadataConfig,
    is_branch_name, is_full_object_id, map_parse_error, normalize_provider_label, operation_failed,
    status_summary_parts,
};
#[cfg(any(test, feature = "test-utils"))]
pub use client::MockReviewRequestClient;
pub(crate) use client::ReviewRequestAdapter;
pub use client::{RealReviewRequestClient, ReviewRequestClient};
pub(crate) use command::{
    ForgeCommand, ForgeCommandError, ForgeCommandOutput, ForgeCommandRunner, ForgeCommandSpan,
    ForgeOperation, RealForgeCommandRunner, command_output_detail,
};
pub(crate) use github::GitHubReviewRequestAdapter;
pub(crate) use gitlab::{GitLabReviewRequestAdapter, VerifiedHosts};
pub use model::{
    AGENTTY_REVIEW_REPLY_MARKER_PREFIX, CreateReviewRequestInput, ForgeComponent, ForgeFuture,
    ForgeKind, ForgeRemote, LinkStackInput, MergeReviewRequestInput, ReviewCheckFailure,
    ReviewCheckHold, ReviewCheckHoldReason, ReviewComment, ReviewCommentAnchorSide,
    ReviewCommentSnapshot, ReviewCommentThread, ReviewRequestAttention, ReviewRequestError,
    ReviewRequestHead, ReviewRequestMergeMode, ReviewRequestMergeOutcome, ReviewRequestMetadata,
    ReviewRequestMetadataFieldUpdate, ReviewRequestState, ReviewRequestSummary, StackLinkOutcome,
    StackUnavailable, UpdateReviewRequestInput, is_github_host, is_gitlab_host,
};
pub(crate) use remote::parse_remote_url;
pub use remote::{detect_remote, remote_repository_path, strip_port};
