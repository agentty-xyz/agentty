//! Asking the user to allow publishing a session's node branches: once per
//! session per process when its node worktrees wait for the decision and the
//! session or its graph is in view, and again whenever the user asks from the
//! graph view.

use ag_session::{NodePublishWait, TranscriptNotice};

use crate::app::App;
use crate::app::graph_view::publish_hold_text;
use crate::app::node_pull_request::{NODE_PUBLISH_REMOTE, SessionRemoteRecord};
use crate::domain::session::SessionId;
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode};
use crate::presentation::execution_graph::GraphView;
use crate::presentation::node_publish_consent::{
    NodePublishChoice, NodePublishConsentDecision, NodePublishConsentPrompt,
};
use crate::presentation::session_document::SessionDocumentRestore;

/// What the graph inspector says when nothing waits for the user's decision.
pub(crate) const NOTHING_TO_DECIDE: &str =
    "Nothing waits for your decision to publish this session's nodes";

/// What a session without a commit identity says: the prompt names the
/// identity the commits are published under, so it cannot open without one.
const NO_COMMIT_IDENTITY: &str = "Git has no commit name and email; set `user.name` and \
                                  `user.email`, then press P in the graph view to decide on \
                                  publishing this session's nodes";

/// What the inspector says while it measures what can be freed, which only
/// it may finish.
const STILL_MEASURING: &str = "Wait for the measuring of what can be freed to finish, then press P";

/// What a session whose remote cannot be named says.
const NO_PUBLISH_REMOTE: &str =
    "Agentty cannot name the repository this session publishes to, so it cannot ask about it";

impl App {
    /// Opens the question for the session in view when its node worktrees
    /// wait for the user's decision and it was not asked since the process
    /// started. Does nothing while the user types, in a popup, or in another
    /// page: the question waits until the session or its graph is shown
    /// again.
    pub(crate) async fn ask_node_publish_consent_if_due(&mut self) {
        let mode = std::mem::replace(&mut self.mode, AppMode::List);
        let restore = match node_publish_restore(mode) {
            Ok(restore) => restore,
            Err(mode) => {
                self.mode = *mode;

                return;
            }
        };
        let session_id = restore.session_id().clone();
        let statuses = &self.services.node_publish_statuses;
        if statuses.session_wait(session_id.as_str()) != Some(NodePublishWait::AwaitingConsent)
            || !statuses.mark_asked(session_id.as_str())
        {
            self.mode = restore.into_mode();

            return;
        }
        match self.node_publish_prompt(&session_id).await {
            Ok(prompt) => {
                self.mode = AppMode::NodePublishConsent {
                    prompt: Box::new(prompt),
                    restore,
                };
            }
            Err(message) => {
                self.mode = restore.into_mode();
                self.append_output_for_session(
                    session_id.as_str(),
                    &TranscriptNotice::PullRequest.format(message),
                )
                .await;
            }
        }
        self.mark_dirty();
    }

    /// Opens the question over the graph inspector `view` when the
    /// session's node worktrees wait for, or were held back by, the user's
    /// decision; otherwise keeps the inspector and says why.
    pub(crate) async fn open_node_publish_consent_from_graph(&mut self, mut view: Box<GraphView>) {
        let prompt = if view.reclaim_loading {
            Err(STILL_MEASURING.to_string())
        } else {
            self.node_publish_prompt(&view.restore.session_id).await
        };
        match prompt {
            Ok(prompt) => {
                self.mode = AppMode::NodePublishConsent {
                    prompt: Box::new(prompt),
                    restore: SessionDocumentRestore::Graph(view),
                };
            }
            Err(message) => {
                view.notice = message;
                self.mode = AppMode::ExecutionGraph(view);
            }
        }
    }

    /// Reads what the question names: the forge and web address of the
    /// repository the session's recorded remote resolves to, and the identity
    /// the commits are published under. Refuses unless the session's node
    /// worktrees wait for, or were held back by, the user's decision.
    async fn node_publish_prompt(
        &self,
        session_id: &SessionId,
    ) -> Result<NodePublishConsentPrompt, String> {
        if !matches!(
            self.services
                .node_publish_statuses
                .session_wait(session_id.as_str()),
            Some(
                NodePublishWait::AwaitingConsent
                    | NodePublishWait::Declined
                    | NodePublishWait::NotConsented
            )
        ) {
            return Err(NOTHING_TO_DECIDE.to_string());
        }
        let Ok(SessionRemoteRecord::Recorded(recorded)) =
            crate::app::node_pull_request::session_remote_record(
                self.services.db(),
                session_id.as_str(),
            )
            .await
        else {
            return Err(NO_PUBLISH_REMOTE.to_string());
        };
        let Ok(remote) = self
            .services
            .review_request_client()
            .detect_remote(ag_git::normalize_repo_url(&recorded.fetch_url))
        else {
            return Err(NO_PUBLISH_REMOTE.to_string());
        };
        let Some(identity) = self
            .services
            .git_client()
            .global_commit_identity()
            .await
            .ok()
            .flatten()
        else {
            return Err(NO_COMMIT_IDENTITY.to_string());
        };

        Ok(NodePublishConsentPrompt::new(
            session_id.clone(),
            remote.forge_kind,
            (NODE_PUBLISH_REMOTE, &remote.web_url),
            ag_session::CommitIdentity {
                name: identity.name,
                email: identity.email,
            },
        ))
    }

    /// Applies the decision a key made in the open question: an answer is
    /// recorded for what the question showed and starts a publishing check,
    /// closing it leaves the decision open, and anything else keeps it open.
    pub(crate) async fn apply_node_publish_consent_decision(
        &mut self,
        decision: NodePublishConsentDecision,
        prompt: Box<NodePublishConsentPrompt>,
        restore: SessionDocumentRestore,
    ) {
        let choice = match decision {
            NodePublishConsentDecision::Stay => {
                self.mode = AppMode::NodePublishConsent { prompt, restore };

                return;
            }
            NodePublishConsentDecision::Later => {
                self.mode = restore.into_mode();

                return;
            }
            NodePublishConsentDecision::Choose(choice) => choice,
        };
        let mut restore = restore;
        if let SessionDocumentRestore::Graph(view) = &mut restore {
            // The check this answer starts has not finished, so the
            // inspector shows what the answer means until it is reloaded.
            view.publish_hold = match choice {
                NodePublishChoice::Allow => None,
                NodePublishChoice::Decline => publish_hold_text(&NodePublishWait::Declined),
            };
        }
        self.mode = restore.into_mode();
        let session_id = prompt.session_id.to_string();
        let decided_at = self.remote_confirmation_time();
        let recorded = self
            .services
            .db()
            .node_pull_requests()
            .record_session_node_publish(&prompt.decision(choice, decided_at))
            .await;
        let notice = match (recorded, choice) {
            (Err(error), _) => format!("Your decision to publish was not recorded: {error}"),
            (Ok(()), NodePublishChoice::Allow) => prompt.allowed_notice(),
            (Ok(()), NodePublishChoice::Decline) => NodePublishConsentPrompt::declined_notice(),
        };
        self.services.check_node_publishing(&session_id);
        self.append_output_for_session(&session_id, &TranscriptNotice::PullRequest.format(notice))
            .await;
    }
}

/// Takes `mode` as the page a question restores when it is a session view
/// or a graph inspector not being typed in; any other mode comes back as it
/// was.
fn node_publish_restore(mode: AppMode) -> Result<SessionDocumentRestore, Box<AppMode>> {
    match mode {
        AppMode::View {
            scroll_offset,
            session_id,
        } => Ok(SessionDocumentRestore::View(ConfirmationViewMode {
            scroll_offset,
            session_id,
        })),
        AppMode::ExecutionGraph(view) if view.editor.is_none() && !view.reclaim_loading => {
            Ok(SessionDocumentRestore::Graph(view))
        }
        mode => Err(Box::new(mode)),
    }
}

#[cfg(test)]
#[path = "node_publish_consent_test.rs"]
mod tests;
