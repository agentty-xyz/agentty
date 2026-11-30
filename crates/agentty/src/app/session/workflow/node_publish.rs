//! What the host finds before publishing the node worktrees of a session,
//! through the stages of [`ag_session::NodePublishCheck`]: the remote's
//! configuration and forge, then the user's decision.

use std::collections::HashMap;

use ag_session::{
    NodePublishCheck, NodePublishConsent, NodePublishConsented, NodePublishProblem,
    NodePublishWait, NodeRemoteRefusal,
};

use super::session_folder;
use crate::app::node_pull_request::{NodePublishStatus, SessionNodePublishStatus};
use crate::app::{AppServices, SessionError, SessionManager};

/// The remote node branches are pushed to.
pub(super) const NODE_PUBLISH_REMOTE: &str = "origin";

impl SessionManager {
    /// Finds whether the node worktrees of `session_id` may be published. A
    /// read that fails is a wait that says so, never an earlier status.
    pub(crate) async fn find_node_publish_status(
        services: &AppServices,
        session_id: &str,
    ) -> SessionNodePublishStatus {
        match Self::session_publish_stage(services, session_id).await {
            Ok(Ok(_consented)) => SessionNodePublishStatus::Worktrees(HashMap::new()),
            Ok(Err(held)) => SessionNodePublishStatus::Session(held),
            Err(error) => {
                tracing::warn!(session_id, %error, "Reading a session to publish failed");

                SessionNodePublishStatus::Session(NodePublishStatus::Wait(
                    NodePublishWait::ReadFailed,
                ))
            }
        }
    }

    /// Goes through the session's stages: the remote must be configured,
    /// on an admitted forge, one Git pushes to, and allowed by the user.
    /// Reads the remote's configuration first and the decision last.
    async fn session_publish_stage(
        services: &AppServices,
        session_id: &str,
    ) -> Result<Result<NodePublishConsented, NodePublishStatus>, SessionError> {
        let folder = session_folder(services.base_path(), session_id);
        let git_client = services.git_client();
        let refusal = git_client
            .remote_refusal(folder.clone(), NODE_PUBLISH_REMOTE.to_string())
            .await?
            .map(node_refusal);
        if refusal == Some(NodeRemoteRefusal::NotConfigured) {
            return Ok(Err(NodePublishStatus::Problem(
                NodePublishProblem::RemoteNotConfigured,
            )));
        }
        let remote = services
            .review_request_client()
            .detect_remote(git_client.repo_url(folder).await?)
            .ok();
        let on_forge =
            match NodePublishCheck::forge(remote.as_ref().map(|remote| remote.forge_kind)) {
                Ok(on_forge) => on_forge,
                Err(wait) => return Ok(Err(NodePublishStatus::Wait(wait))),
            };
        let on_remote = match on_forge.remote(refusal) {
            Ok(on_remote) => on_remote,
            Err(problem) => return Ok(Err(NodePublishStatus::Problem(problem))),
        };
        let decision = services
            .db()
            .node_pull_requests()
            .load_session_node_publish(session_id)
            .await?;
        let repository_url = remote.map_or_else(String::new, |remote| remote.web_url);
        let consent =
            NodePublishConsent::of(decision.as_ref(), NODE_PUBLISH_REMOTE, &repository_url);

        Ok(on_remote.consent(consent).map_err(NodePublishStatus::Wait))
    }
}

/// The publishing refusal `refusal` stands for.
pub(super) fn node_refusal(refusal: ag_git::RemoteRefusal) -> NodeRemoteRefusal {
    match refusal {
        ag_git::RemoteRefusal::NotConfigured => NodeRemoteRefusal::NotConfigured,
        ag_git::RemoteRefusal::PushUrlDiffers => NodeRemoteRefusal::PushUrlDiffers,
        ag_git::RemoteRefusal::SeveralUrls => NodeRemoteRefusal::SeveralUrls,
        ag_git::RemoteRefusal::Mirror => NodeRemoteRefusal::Mirror,
    }
}

#[cfg(test)]
#[path = "node_publish_test.rs"]
pub(super) mod tests;
