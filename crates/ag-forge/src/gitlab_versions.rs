//! `GitLab` version gate for graph-node calls: the server and `glab` must be
//! at least the versions node calls were checked against.

use std::collections::HashMap;
use std::sync::Arc;

use serde::Deserialize;
use tokio::sync::{Mutex, OnceCell};

use super::GitLabReviewRequestAdapter;
use crate::forge_version::ToolVersion;
use crate::{
    ForgeCommand, ForgeComponent, ForgeFuture, ForgeKind, ForgeRemote, ReviewRequestError,
    ReviewRequestOperations,
};

/// Lowest `GitLab` server version node calls were checked against.
pub(crate) const MINIMUM_SERVER_VERSION: ToolVersion = ToolVersion::new(15, 6, 0);
/// Lowest `glab` version node calls were checked against.
pub(crate) const MINIMUM_CLI_VERSION: ToolVersion = ToolVersion::new(1, 133, 0);

/// The hosts whose versions a node call already found supported in this
/// process, shared by every adapter the production client builds.
#[derive(Clone, Default)]
pub(crate) struct VerifiedHosts {
    /// One cell per host, set once a check passed. The map's lock is held
    /// only to find or add a cell, never across a command, so a slow host
    /// never holds up another.
    hosts: Arc<Mutex<HashMap<String, Arc<OnceCell<()>>>>>,
}

/// The server's answer to `GET /version`.
#[derive(Deserialize)]
struct ServerVersionResponse {
    version: String,
}

impl GitLabReviewRequestAdapter {
    /// Builds the `glab version` command.
    pub(crate) fn cli_version_command(remote: &ForgeRemote) -> ForgeCommand {
        Self::gitlab_command(remote, "glab", vec!["version".to_string()])
    }

    /// Builds the `glab api` command reading the server's version.
    pub(crate) fn server_version_command(remote: &ForgeRemote) -> ForgeCommand {
        Self::gitlab_command(
            remote,
            "glab",
            vec![
                "api".to_string(),
                "--hostname".to_string(),
                remote.host.clone(),
                "/version".to_string(),
            ],
        )
    }

    /// Refuses the first node call for `remote`'s host unless `glab` and the
    /// server are at least the minimum versions, then remembers the host as
    /// checked for the rest of the process. A refusal is not remembered, so
    /// an upgrade or a failed read heals on the next call. Concurrent first
    /// calls wait for one check.
    pub(crate) fn ensure_supported_versions(
        &self,
        remote: &ForgeRemote,
    ) -> ForgeFuture<Result<(), ReviewRequestError>> {
        let operations = self.operations.clone();
        let verified_hosts = Arc::clone(&self.verified_hosts.hosts);
        let remote = remote.clone();

        Box::pin(async move {
            let cell = Arc::clone(
                verified_hosts
                    .lock()
                    .await
                    .entry(remote.host.clone())
                    .or_default(),
            );

            // Calls that find the cell empty wait for the one running the
            // check; when it fails, the next of them runs it again.
            cell.get_or_try_init(|| async {
                Self::check_cli_version(&operations, &remote).await?;

                Self::check_server_version(&operations, &remote).await
            })
            .await?;

            Ok(())
        })
    }

    /// Reads `glab`'s version and refuses one below the minimum.
    async fn check_cli_version(
        operations: &ReviewRequestOperations,
        remote: &ForgeRemote,
    ) -> Result<(), ReviewRequestError> {
        let output = operations
            .run_review_command(
                remote,
                Self::cli_version_command(remote),
                "read glab version",
            )
            .await?;
        // `glab` prints its version to both streams today; either one counts.
        let found =
            ToolVersion::find_in(&output.stdout).or_else(|| ToolVersion::find_in(&output.stderr));

        Self::require_version(ForgeComponent::Cli, found, MINIMUM_CLI_VERSION)
    }

    /// Reads the server's version and refuses one below the minimum.
    async fn check_server_version(
        operations: &ReviewRequestOperations,
        remote: &ForgeRemote,
    ) -> Result<(), ReviewRequestError> {
        let output = operations
            .run_review_command(
                remote,
                Self::server_version_command(remote),
                "read GitLab version",
            )
            .await?;
        let found = serde_json::from_str::<ServerVersionResponse>(&output.stdout)
            .ok()
            .and_then(|response| ToolVersion::parse(response.version.trim()));

        Self::require_version(ForgeComponent::Server, found, MINIMUM_SERVER_VERSION)
    }

    /// Accepts `found` when it is at least `needed`; a version that could not
    /// be read is refused, never assumed.
    fn require_version(
        component: ForgeComponent,
        found: Option<ToolVersion>,
        needed: ToolVersion,
    ) -> Result<(), ReviewRequestError> {
        if found.is_some_and(|found| found >= needed) {
            return Ok(());
        }

        Err(ReviewRequestError::UnsupportedVersion {
            forge_kind: ForgeKind::GitLab,
            component,
            found: found.map(|found| found.to_string()),
            needed: needed.to_string(),
        })
    }
}
