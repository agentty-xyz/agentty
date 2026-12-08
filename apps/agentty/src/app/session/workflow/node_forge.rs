//! The forge's part of publishing a node worktree, once its branch holds
//! the head: open the draft pull request, or adopt the one a lookup finds,
//! and read an open one before a new head is pushed to it.
//!
//! It runs inside the same hold of the worktree's Env gate as the push.
//! Each record transition applies once, and the chat notice is handed to
//! the reducer only after its transition applied, so it is written at most
//! once across runs and restarts: an exit in between loses it rather than
//! repeating it. The address stored is the one the forge adapter composed
//! from the remote and the number, never one the forge answered, and an
//! adopted title is cleaned before it is stored.

use ag_forge::{CreateReviewRequestInput, ReviewRequestError};
use ag_session::{
    NodePublishProblem, NodePublishStep, NodePublishWait, NodePullRequest, NodePullRequestBaseLine,
    NodePullRequestChoice, NodePullRequestNotice, NodePullRequestState, NodePullRequestText,
    NodeTextCleaners, TaskWorktreeId, TranscriptNotice, clean_forge_title,
};
use ag_store::NodePullRequestFound;

use super::node_push::{Halt, ReadyWorktree, applied, node_intent, stop, waiting};
use crate::app::node_pull_request::NodePublishStatus;
use crate::app::{AppEvent, AppServices, SessionManager};
use crate::infra::db::TaskWorktreeState;

impl SessionManager {
    /// Records the pull request of `record`'s generation, whose branch holds
    /// the head: adopts an open one, records a merged or closed one as
    /// final, which is never opened again, and creates the draft when the
    /// branch has none. A create that fails is followed by exactly one more
    /// lookup, which adopts what the create may have opened anyway; when
    /// that finds nothing either, the create's problem is stored, and when
    /// it fails, its own.
    pub(super) async fn open_node_pull_request(
        services: &AppServices,
        ready: &ReadyWorktree<'_>,
        record: &NodePullRequest,
    ) -> Result<(), Halt> {
        if let NodePullRequestChoice::Adopt(head) | NodePullRequestChoice::Finished(head) =
            Self::find_node_pull_request(services, ready, record).await?
        {
            return record_found(services, ready, record, &head).await;
        }
        Self::check_before_create(services, ready, record).await?;
        let problem = match Self::create_node_pull_request(services, ready, record).await? {
            Ok(found) => {
                let records = services.db().node_pull_requests();
                applied(
                    records
                        .record_node_pull_request_found(
                            &record.worktree,
                            record.generation,
                            &found,
                            NodePullRequestState::Open,
                        )
                        .await?,
                )?;
                let notice =
                    found_notice(record, &found).opened(&record.base_branch, &found.web_url);
                write_node_notice(services, &record.worktree, &notice);

                return Ok(());
            }
            Err(problem) => problem,
        };
        match Self::find_node_pull_request(services, ready, record).await? {
            NodePullRequestChoice::Adopt(head) | NodePullRequestChoice::Finished(head) => {
                record_found(services, ready, record, &head).await
            }
            NodePullRequestChoice::Create => Err(stop(services, Some(record), problem, None).await),
        }
    }

    /// Reads the open pull request of `record` before a new head is pushed
    /// to it. One still open takes the head in place: same generation, same
    /// pull request, the branch it targets kept. One merged or closed since
    /// the last read is recorded so, and the next generation takes the
    /// head.
    pub(super) async fn refresh_node_pull_request(
        services: &AppServices,
        ready: &ReadyWorktree<'_>,
        record: &NodePullRequest,
    ) -> Result<(), Halt> {
        let display_id = record.display_id.clone().unwrap_or_default();
        let read = services
            .review_request_client()
            .review_request_head(ready.forge.clone(), display_id.clone())
            .await;
        let head = match read {
            Ok(head) => head,
            Err(error) => return Err(forge_stop(services, record, &error).await),
        };
        let records = services.db().node_pull_requests();
        if let NodePublishStep::Begin {
            generation,
            previous_intent,
        } = NodePublishStep::after_refresh(record, &ready.head, head.state)
        {
            // The branch the forge shows the pull request targeting is its
            // base; the intent takes the branch the worktree is built on
            // once the two are the same, which a pull request moved onto a
            // new base reaches, and keeps what the record holds until then.
            let target = Self::node_target_branch(services, ready).await?;
            let intent = if head.target_branch == target {
                node_intent(ready, generation, target)
            } else {
                let mut kept = node_intent(ready, generation, record.base_branch.clone());
                kept.base_worktree.clone_from(&record.base_worktree);
                kept
            };

            return applied(records.begin_node_publish(&intent, previous_intent).await?);
        }
        // Only a merged or closed pull request is left; the store refuses
        // to finish a record in any other state.
        let state = NodePullRequestState::of_forge(head.state);
        applied(
            records
                .record_node_pull_request_finished(&record.worktree, record.generation, state)
                .await?,
        )?;
        // An open record holds the display id it was read by.
        let notice = NodePullRequestNotice {
            display_id: &display_id,
            forge: ready.forge.forge_kind,
            is_draft: record.is_draft,
            node: &record.node_id,
        };
        let merged = state == NodePullRequestState::Merged;
        write_node_notice(services, &record.worktree, &notice.finished(merged));

        Ok(())
    }

    /// Looks up the pull requests of `record`'s branch and chooses this
    /// generation's among those into its base branch, leaving out the
    /// merged and closed ones of earlier generations. A lookup that fails
    /// stops with its problem stored.
    async fn find_node_pull_request(
        services: &AppServices,
        ready: &ReadyWorktree<'_>,
        record: &NodePullRequest,
    ) -> Result<NodePullRequestChoice, Halt> {
        let earlier = services
            .db()
            .node_pull_requests()
            .list_node_pull_request_display_ids(&record.worktree)
            .await?
            .into_iter()
            .filter(|(generation, _)| *generation < record.generation)
            .map(|(_, display_id)| display_id)
            .collect::<Vec<_>>();
        let found = services
            .review_request_client()
            .find_all_by_source_branch(ready.forge.clone(), record.head_branch.clone())
            .await;

        match found {
            Ok(found) => Ok(NodePullRequestChoice::choose(
                &found,
                &record.base_branch,
                &earlier,
            )),
            Err(error) => Err(forge_stop(services, record, &error).await),
        }
    }

    /// Goes on to a create only while `record` is still the pushed latest
    /// generation, on the same intent and pushed commit, and its worktree is
    /// still ready, so a create never runs for a record another run moved
    /// on, or in a folder being removed.
    async fn check_before_create(
        services: &AppServices,
        ready: &ReadyWorktree<'_>,
        record: &NodePullRequest,
    ) -> Result<(), Halt> {
        let latest = services
            .db()
            .node_pull_requests()
            .load_node_pull_request(&record.worktree)
            .await?;
        let unchanged = latest.is_some_and(|latest| {
            latest.generation == record.generation
                && latest.state == NodePullRequestState::Pushed
                && latest.intended_commit == record.intended_commit
                && latest.pushed_commit == record.pushed_commit
        });
        if !unchanged {
            return Err(Halt::Status(NodePublishStatus::Problem(
                NodePublishProblem::LostStoreRace,
            )));
        }
        let row = services
            .db()
            .task_worktrees()
            .load_task_worktree(&ready.row.id)
            .await?;
        if !row.is_some_and(|row| row.state == TaskWorktreeState::Ready) {
            return Err(waiting(NodePublishWait::WorktreeNotReady));
        }

        Ok(())
    }

    /// Creates the draft of `record` into its base branch, titled and
    /// described from the head commit's message with host lines first, and
    /// returns what to record, or the problem when the forge refused or
    /// answered with an identity this remote does not use.
    async fn create_node_pull_request(
        services: &AppServices,
        ready: &ReadyWorktree<'_>,
        record: &NodePullRequest,
    ) -> Result<Result<NodePullRequestFound, NodePublishProblem>, Halt> {
        let message = services
            .git_client()
            .head_commit_message(ready.folder.clone())
            .await?;
        let text = NodePullRequestText::compose(
            &record.worktree,
            message.as_deref(),
            &NodePullRequestBaseLine::branch(&record.base_branch),
            NodeTextCleaners::FORGE,
        );
        let input = CreateReviewRequestInput {
            body: Some(text.body),
            source_branch: record.head_branch.clone(),
            target_branch: record.base_branch.clone(),
            title: text.title.clone(),
            for_graph_node: true,
        };
        let created = services
            .review_request_client()
            .create_review_request(ready.forge.clone(), input)
            .await;
        let summary = match created {
            Ok(summary) => summary,
            Err(error) => {
                let error_detail = error.detail_message();
                tracing::warn!(error = error_detail, "Opening a node's draft failed");

                return Ok(Err(NodePublishProblem::of_forge_error(&error)));
            }
        };
        let Some(web_url) = ready.forge.review_request_url(&summary.display_id) else {
            tracing::warn!("The forge answered a node's draft with an identity it does not use");

            return Ok(Err(NodePublishProblem::ForgeCallFailed));
        };

        Ok(Ok(NodePullRequestFound {
            display_id: summary.display_id,
            forge_kind: ready.forge.forge_kind,
            web_url,
            title: text.title,
            is_draft: true,
        }))
    }
}

/// Hands `detail` to the reducer as a lasting `[Pull Request]` notice of
/// the session of `worktree`, which stores it and shows it in the chat.
pub(super) fn write_node_notice(services: &AppServices, worktree: &TaskWorktreeId, detail: &str) {
    // The reducer may already be gone during shutdown.
    let _ = services
        .event_sender()
        .send(AppEvent::SessionWorkflowNoticeWritten {
            notice: TranscriptNotice::PullRequest.format(detail),
            session_id: worktree.session_id.clone(),
        });
}

/// Records `head`, which a lookup found for `record`'s generation, in its
/// own state, and says so in the chat.
async fn record_found(
    services: &AppServices,
    ready: &ReadyWorktree<'_>,
    record: &NodePullRequest,
    head: &ag_forge::ReviewRequestHead,
) -> Result<(), Halt> {
    let state = NodePullRequestState::of_forge(head.state);
    let found = NodePullRequestFound {
        display_id: head.display_id.clone(),
        forge_kind: ready.forge.forge_kind,
        web_url: head.web_url.clone(),
        title: clean_forge_title(&head.title)
            .unwrap_or_else(|| NodePullRequestText::host_title(&record.worktree)),
        is_draft: head.is_draft,
    };
    applied(
        services
            .db()
            .node_pull_requests()
            .record_node_pull_request_found(&record.worktree, record.generation, &found, state)
            .await?,
    )?;
    let notice = found_notice(record, &found);
    let detail = match state {
        NodePullRequestState::Open => notice.found(&found.web_url),
        NodePullRequestState::Merged => notice.finished(true),
        _ => notice.finished(false),
    };
    write_node_notice(services, &record.worktree, &detail);

    Ok(())
}

/// The notice of `found`, recorded for `record`.
fn found_notice<'notice>(
    record: &'notice NodePullRequest,
    found: &'notice NodePullRequestFound,
) -> NodePullRequestNotice<'notice> {
    NodePullRequestNotice {
        display_id: &found.display_id,
        forge: found.forge_kind,
        is_draft: found.is_draft,
        node: &record.node_id,
    }
}

/// Stores the problem a forge call that failed with `error` stands for on
/// `record`, and logs what the forge said.
async fn forge_stop(
    services: &AppServices,
    record: &NodePullRequest,
    error: &ReviewRequestError,
) -> Halt {
    let error_detail = error.detail_message();
    tracing::warn!(error = error_detail, "A node's forge call failed");

    stop(
        services,
        Some(record),
        NodePublishProblem::of_forge_error(error),
        None,
    )
    .await
}

#[cfg(test)]
#[path = "node_forge_test.rs"]
mod tests;
