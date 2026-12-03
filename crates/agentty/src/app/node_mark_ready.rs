//! Marking the draft pull request of a green node ready for review, in the
//! background so the reducer never waits on the forge.
//!
//! [`plan_node_follow_up`](crate::app::node_follow_up::plan_node_follow_up)
//! chooses [`NodeFollowUp::MarkReady`] once per head commit and the reducer
//! stores its key first. The request then asks the forge to mark the draft
//! ready, reads the draft flag back, records the status the poll would have
//! written, and says in the chat what the forge answered. The host never
//! merges: its notice tells the user to.

use std::sync::Arc;

use ag_forge::{ForgeKind, ForgeRemote, ReviewRequestAttention, ReviewRequestClient};
use ag_session::{NodePullRequest, NodePullRequestNotice, TranscriptNotice};
use ag_store::NodePullRequestStatus;

use crate::app::node_check_follow_up::{
    EffectOutcome, NoticeSubject, follow_up_notice, forge_remote_of_record, logged,
};
use crate::app::node_follow_up::NodeFollowUp;
use crate::app::node_pull_request_sync::ready_status_text;
use crate::app::{App, AppEvent, spawn};
use crate::infra::clock::{Clock, unix_timestamp_seconds};
use crate::infra::db::AppRepositories;

/// One draft to mark ready for review, with what its notice and its stored
/// status need.
struct MarkReady {
    /// The forge client that marks the draft and reads it back.
    client: Arc<dyn ReviewRequestClient>,
    /// Wall clock that dates the stored status.
    clock: Arc<dyn Clock>,
    /// Store that records the status.
    db: AppRepositories,
    /// The draft's display id, such as `#12`.
    display_id: String,
    /// Forge that hosts the draft.
    forge: ForgeKind,
    /// Commit whose checks passed.
    head_commit: String,
    /// The node pull request record the draft belongs to.
    record: NodePullRequest,
    /// The draft's forge remote.
    remote: ForgeRemote,
    /// What the store keeps of the checks once the draft is ready.
    status_summary: String,
}

impl MarkReady {
    /// Marks the draft ready and returns the chat notice of what came of it.
    async fn run(self) -> String {
        let outcome = match self.mark_and_confirm().await {
            Ok(()) => EffectOutcome::Started,
            Err(error) => EffectOutcome::Failed(error),
        };
        let action = NodeFollowUp::MarkReady {
            head_commit: self.head_commit.clone(),
        };
        let subject = NoticeSubject {
            base_branch: &self.record.base_branch,
            notice: NodePullRequestNotice {
                display_id: &self.display_id,
                forge: self.forge,
                is_draft: self.record.is_draft,
                node: &self.record.node_id,
            },
        };

        follow_up_notice(&action, subject, 0, &outcome)
    }

    /// Asks the forge to mark the draft ready, confirms that it no longer
    /// shows a draft, and stores that.
    ///
    /// The store keeps the status only while the record is still the latest,
    /// open, and on the commit it was pushed at, and no later read was
    /// stored, so a poll that read the draft before this one never brings the
    /// draft flag back.
    async fn mark_and_confirm(&self) -> Result<(), String> {
        self.client
            .mark_ready_for_review(self.remote.clone(), self.display_id.clone())
            .await
            .map_err(|error| error.detail_message())?;
        let head = self
            .client
            .review_request_head(self.remote.clone(), self.display_id.clone())
            .await
            .map_err(|error| format!("it could not be read back: {}", error.detail_message()))?;
        if head.is_draft {
            return Err("the forge still shows it as a draft".to_string());
        }
        let status = NodePullRequestStatus {
            is_draft: false,
            pushed_commit: self.record.pushed_commit.clone(),
            refreshed_at: unix_timestamp_seconds(self.clock.as_ref()),
            status_summary: Some(self.status_summary.clone()),
        };
        let stored = self
            .db
            .node_pull_requests()
            .record_node_pull_request_status(&self.record.worktree, self.record.generation, &status)
            .await;
        logged(stored, "Recording a node's ready pull request failed");

        Ok(())
    }
}

impl App {
    /// Asks the forge in the background to mark `record`'s draft ready for
    /// review, because its checks at `head_commit` passed as `attention`
    /// reports. The chat notice of what the forge answered is sent when it
    /// has; the outcome is a failure at once when the draft's forge remote
    /// cannot be named.
    pub(crate) fn start_node_mark_ready(
        &self,
        record: &NodePullRequest,
        subject: NoticeSubject<'_>,
        head_commit: &str,
        attention: &ReviewRequestAttention,
    ) -> EffectOutcome {
        let client = self.services.review_request_client();
        let remote = match forge_remote_of_record(client.as_ref(), record) {
            Ok(remote) => remote,
            Err(error) => return EffectOutcome::Failed(error),
        };
        let request = MarkReady {
            client,
            clock: self.services.clock(),
            db: self.services.db().clone(),
            display_id: subject.notice.display_id.to_string(),
            forge: subject.notice.forge,
            head_commit: head_commit.to_string(),
            record: record.clone(),
            remote,
            status_summary: ready_status_text(attention, &record.base_branch),
        };
        let event_sender = self.services.event_sender();
        let session_id = record.worktree.session_id.clone();
        let guard = self.node_forge_requests.start(record.worktree.clone());

        spawn::spawn_detached(async move {
            let notice = request.run().await;
            // Fire-and-forget: the reducer may be gone during shutdown.
            let _ = event_sender.send(AppEvent::SessionWorkflowNoticeWritten {
                notice: TranscriptNotice::PullRequest.format(notice),
                session_id,
            });
            drop(guard);
        });

        EffectOutcome::Started
    }
}
