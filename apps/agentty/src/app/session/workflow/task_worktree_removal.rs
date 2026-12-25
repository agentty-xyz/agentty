//! Removal of task worktree Envs before their session ends.
//!
//! Every removal goes through [`SessionManager::remove_task_worktree`]. It
//! waits briefly for both Env gates, outside the worktree cleanup lane so a
//! busy worktree never delays another worktree's creation, then, under the
//! lane, reads what the worktree holds and decides from that alone. Only
//! when its reason lets it delete what it found does it retire the record,
//! which refuses while a node works there, and remove the worktree. Work
//! that exists nowhere else, uncommitted changes or commits, goes only for a
//! reason a confirmation stated. [`SessionManager::reconcile_task_worktrees`]
//! picks the reason for each worktree a session keeps.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_git::WorktreeLock;
use ag_session::{
    EnvId, ExecutionGraph, ExecutionGraphProgress, GraphExecutionRef, GraphNodeProgress,
    GraphNodeStatus, TASK_WORKTREE_LIMIT, TaskWorktreeId, TranscriptNotice,
};
use tracing::warn;

use super::task_worktree::TaskWorktreeResources;
use super::{SessionTaskService, session_folder};
use crate::app::command_gateway::DiscardTaskWorktreeRequest;
use crate::app::graph_view::GRAPH_CHANGED;
use crate::app::session::SessionError;
use crate::app::{AppEvent, AppServices, SessionManager, spawn};
use crate::domain::session::SessionId;
use crate::domain::session_message::SessionTranscript;
use crate::infra::db::{
    TaskWorktreeRetirement, TaskWorktreeRetirementCheck, TaskWorktreeRow, TaskWorktreeState,
};

/// How long removal waits for a turn that settled in the worktree to
/// release its leases; a worktree still held stays for the next pass.
const ENV_SETTLE_TIMEOUT: Duration = Duration::from_millis(250);

/// Why a task worktree goes, which decides what its removal may discard.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TaskWorktreeRemovalReason {
    /// Its removal began earlier and was cut off. Nothing records what
    /// allowed it, so a worktree that still holds work is put back.
    Unfinished,
    /// Its creation was interrupted or failed, so no node ever ran there. A
    /// branch of its name holding other work stays, with its checkout.
    Interrupted,
    /// Its record predates graph owners, so nothing can use it. Only a
    /// worktree holding nothing goes; otherwise the work stays on disk.
    Ownerless,
    /// The user canceled its running owner, or the owner's graph, through a
    /// confirmation that said its uncommitted changes go; a worktree
    /// holding commits stays.
    OwnerCanceled,
    /// Its owner stopped otherwise: it failed, succeeded, or was stopped
    /// without that confirmation. Only a worktree holding nothing goes.
    OwnerStopped,
    /// Its session merged or was archived. Only a worktree holding nothing
    /// goes.
    SessionEnded,
    /// Its pull request merged, and the forge's head of it was
    /// `merged_head`. The worktree goes, with its branch, only while that
    /// branch still points at `merged_head`, its checkout is on the branch,
    /// and its folder holds no uncommitted change: then nothing in it is
    /// missing from what merged.
    Integrated {
        /// The commit the forge showed at the head of the merged pull
        /// request.
        merged_head: String,
    },
    /// The user asked to discard it with `d`.
    Discarded {
        /// Whether the user typed `discard` for what it holds.
        confirmed: bool,
    },
}

impl TaskWorktreeRemovalReason {
    /// Whether removal may drop changes not committed on the branch.
    fn discards_uncommitted(&self) -> bool {
        matches!(
            self,
            Self::Interrupted | Self::OwnerCanceled | Self::Discarded { confirmed: true }
        )
    }

    /// Whether removal may delete a branch holding commits since its base.
    /// The commits of an integrated worktree are the ones that merged,
    /// which its inspection checks instead.
    fn discards_commits(&self) -> bool {
        matches!(self, Self::Discarded { confirmed: true })
    }

    /// Whether this reason still applies to a record in `state`: each was
    /// decided from the record's state, which may have changed since, and
    /// a reason applied to another state could drop work it never saw.
    fn fits(&self, state: TaskWorktreeState) -> bool {
        match self {
            Self::Unfinished => state == TaskWorktreeState::Removing,
            Self::Interrupted => state == TaskWorktreeState::Creating,
            Self::Discarded { .. } => state != TaskWorktreeState::Creating,
            Self::Ownerless
            | Self::OwnerCanceled
            | Self::OwnerStopped
            | Self::SessionEnded
            | Self::Integrated { .. } => state == TaskWorktreeState::Ready,
        }
    }
}

/// What [`SessionManager::remove_task_worktree`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TaskWorktreeRemoval {
    /// The directory, Git record, branch, and record are gone.
    Removed,
    /// The record is gone, so the place is free, but this work, which is
    /// not Agentty's, stays on disk.
    Released(String),
    /// The worktree stays because it holds this work.
    Kept(String),
    /// A removal that was cut off found this work, so the worktree is back
    /// in use, ready for `d` when it still has its checkout.
    Restored {
        /// Whether the record is ready again, so `d` can discard it.
        ready: bool,
        /// What it holds.
        work: String,
    },
    /// A node works in the worktree, or its branch is being restacked, so
    /// it stays.
    Busy,
    /// The record or its owner changed since the removal was decided.
    Changed,
    /// The worktree has no record.
    Missing,
    /// These unstarted nodes still need the worktree, so it stays.
    Needed(Vec<String>),
}

impl TaskWorktreeRemoval {
    /// Whether the worktree no longer counts toward its session's limit.
    pub(crate) fn frees_place(&self) -> bool {
        matches!(self, Self::Removed | Self::Released(_))
    }

    /// Why a worktree that stays, because of what it holds or what still
    /// uses it, stays, in the words the graph view shows; `None` for any
    /// other outcome.
    pub(super) fn why_kept(&self) -> Option<String> {
        match self {
            Self::Kept(work) => Some(work.clone()),
            Self::Busy => Some("a node is still working in it".to_string()),
            Self::Changed => Some("its node or record changed while it was checked".to_string()),
            Self::Needed(nodes) => {
                Some(format!("nodes still to run need it ({})", nodes.join(", ")))
            }
            Self::Removed | Self::Released(_) | Self::Restored { .. } | Self::Missing => None,
        }
    }
}

/// What a task worktree holds that exists nowhere else.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct TaskWorktreeWork {
    /// Its branch holds commits since its base commit, or its checkout is
    /// on a commit its branch does not point at.
    pub(crate) commits: bool,
    /// Its folder holds changes not committed on its branch.
    pub(crate) uncommitted: bool,
}

/// Confirmations and reports a process keeps about task worktrees.
///
/// A confirmed cancel is bound to the execution it stopped, and lives only
/// in memory: after a restart a canceled owner keeps its changes.
#[derive(Clone, Default)]
pub(crate) struct TaskWorktreeLedger {
    confirmed_cancels: Arc<Mutex<HashMap<TaskWorktreeId, GraphExecutionRef>>>,
    confirmed_session_cancels: Arc<Mutex<HashSet<String>>>,
    reported: Arc<Mutex<HashSet<String>>>,
}

impl TaskWorktreeLedger {
    /// Records that the user canceled `execution`, the owner's in
    /// `worktree`, through a confirmation that said its uncommitted changes
    /// go.
    pub(crate) fn confirm_cancel(&self, worktree: TaskWorktreeId, execution: GraphExecutionRef) {
        self.confirmed_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(worktree, execution);
    }

    /// Whether the user confirmed canceling `execution` in `worktree`.
    pub(crate) fn confirms_cancel(
        &self,
        worktree: &TaskWorktreeId,
        execution: &GraphExecutionRef,
    ) -> bool {
        self.confirmed_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(worktree)
            == Some(execution)
    }

    /// Forgets the confirmed cancel in `worktree`, once a removal used it or
    /// unstarted nodes still needed the worktree, so it never covers a
    /// later node's changes there.
    pub(crate) fn forget_cancel(&self, worktree: &TaskWorktreeId) {
        self.confirmed_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(worktree);
    }

    /// Records that the user confirmed canceling session `session_id` in
    /// the terminal, whose prompt said how many standalone worktrees, with
    /// their work, the cancel deletes.
    pub(crate) fn confirm_session_cancel(&self, session_id: &str) {
        self.confirmed_session_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(session_id.to_string());
    }

    /// Whether the user confirmed canceling `session_id` in the terminal,
    /// forgetting the confirmation.
    pub(crate) fn take_session_cancel(&self, session_id: &str) -> bool {
        self.confirmed_session_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id)
    }

    /// Whether `key` has not been reported yet, recording it.
    fn first_report(&self, key: String) -> bool {
        self.reported
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key)
    }
}

/// What a worktree holds, read under both Env gates and the cleanup lane.
struct TaskWorktreeInspection {
    /// Head of the worktree's branch, when it exists.
    branch_head: Option<String>,
    /// Whether its checkout is on a commit its branch does not point at.
    detached: bool,
    /// What occupies the worktree's path.
    folder: FolderKind,
    /// Whether Git's record of the worktree is locked by Agentty itself:
    /// the record of a worktree Agentty left being created, whose
    /// interrupted `git worktree add` keeps its lock.
    own_lock: bool,
    /// The reason of a lock someone else placed on Git's record.
    foreign_lock: Option<String>,
    /// Whether another worktree, such as one someone moved, is checked out
    /// on the branch.
    checked_out_elsewhere: bool,
    /// Repository whose branch and worktree records the worktree uses.
    repo_root: PathBuf,
    /// What it holds that exists nowhere else.
    work: TaskWorktreeWork,
}

/// What occupies a task worktree's path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FolderKind {
    /// A real directory, which removal deletes without following links in
    /// it.
    Directory,
    /// A symbolic link or file, which removal unlinks without touching
    /// what a link points at.
    Entry,
    /// Nothing.
    Missing,
}

impl TaskWorktreeInspection {
    /// The work `reason` may not discard, or `None` when the worktree may
    /// go. A lock someone placed keeps everything.
    fn work_kept_by(&self, reason: &TaskWorktreeRemovalReason, branch: &str) -> Option<String> {
        if self.checked_out_elsewhere {
            return Some(format!(
                "its branch `{branch}` is checked out at another path"
            ));
        }
        if let Some(lock) = &self.foreign_lock {
            return Some(format!(
                "Git keeps its record locked ({}); unlock it with `git worktree unlock` first",
                if lock.is_empty() {
                    "no reason given"
                } else {
                    lock
                }
            ));
        }
        if let TaskWorktreeRemovalReason::Integrated { merged_head } = reason {
            // Its commits are the merged ones only while the branch is at
            // the merged head and the checkout is on the branch.
            if self.branch_head.as_deref() != Some(merged_head.as_str()) {
                return Some(format!(
                    "its branch `{branch}` is not at the commit that merged"
                ));
            }
            if self.detached {
                return Some(format!("its checkout is not on its branch `{branch}`"));
            }
        } else if self.work.commits && !reason.discards_commits() {
            return Some(format!("its branch `{branch}` holds commits"));
        }
        if self.work.uncommitted && !reason.discards_uncommitted() {
            return Some(format!(
                "its folder holds changes not committed on `{branch}`"
            ));
        }

        None
    }
}

impl SessionManager {
    /// Removes task worktree `id` for `reason` once its record retires
    /// under `check`; a later pull request slice calls this on merge or
    /// close.
    ///
    /// # Errors
    /// Returns an error when the identifier could name a path outside the
    /// worktree base, or when a database, Git, or filesystem step fails;
    /// before retirement nothing has changed, and after it a later
    /// reconcile finishes or puts back what is left.
    pub(crate) async fn remove_task_worktree(
        services: &AppServices,
        id: &TaskWorktreeId,
        reason: TaskWorktreeRemovalReason,
        check: &TaskWorktreeRetirementCheck,
    ) -> Result<TaskWorktreeRemoval, SessionError> {
        Self::remove_task_worktree_settling(services, id, (reason, check), ENV_SETTLE_TIMEOUT).await
    }

    /// Removes what every task worktree of `session_id` no longer needs:
    /// it finishes removals that were cut off, discards interrupted or
    /// failed creations, and removes the worktrees of stopped owners, and
    /// every worktree once `session_ended`, unless they hold work their
    /// reason may not discard or unstarted nodes still need them. Returns
    /// how many places it freed; freeing any wakes graph drivers and
    /// refreshes the session's views. The session's chat hears once about
    /// work left on disk, a worktree put back, and a removal that fails.
    pub(crate) async fn reconcile_task_worktrees(
        services: &AppServices,
        session_id: &str,
        session_ended: bool,
    ) -> usize {
        let reconciled =
            Self::reconcile_session_task_worktrees(services, session_id, session_ended).await;
        if reconciled.is_err() {
            warn!("failed to read a session's task worktrees or graphs to reconcile them");
        }

        reconciled.unwrap_or(0)
    }

    /// See [`Self::reconcile_task_worktrees`].
    ///
    /// # Errors
    /// Returns an error when the session's records or graphs cannot be
    /// read.
    async fn reconcile_session_task_worktrees(
        services: &AppServices,
        session_id: &str,
        session_ended: bool,
    ) -> Result<usize, SessionError> {
        let rows = services
            .db()
            .task_worktrees()
            .list_task_worktrees(session_id)
            .await?;
        if rows.is_empty() {
            return Ok(0);
        }
        let graphs = Self::session_graph_states(services, session_id).await?;
        let ledger = &services.task_worktree_ledger;
        let ready = rows
            .iter()
            .filter(|row| row.state == TaskWorktreeState::Ready)
            .map(|row| row.id.clone())
            .collect::<Vec<_>>();
        let mut freed = 0;
        for row in rows {
            // A merged pull request proves a node's worktree integrated, or
            // says why it stays; without one, the ordinary reasons apply.
            let mut merged = Self::merged_node(services, &row, &graphs, session_ended).await;
            let planned = merged.as_ref().and_then(|merged| merged.plan.clone());
            let Some((reason, check)) =
                planned.or_else(|| removal_reason(&row, &graphs, session_ended, ledger))
            else {
                continue;
            };
            // A stopped owner's worktree that unstarted nodes still need
            // stays, decided from the store before its Env gates are taken,
            // so no node waits for them; retirement checks it again.
            let dependents = if matches!(check, TaskWorktreeRetirementCheck::OwnerParked { .. }) {
                graphs
                    .iter()
                    .flat_map(|(graph, progress)| {
                        graph.worktree_dependents(progress, &row.id, &ready)
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            // A confirmed cancel covers one attempt only, also when a merge's
            // proof took the attempt's place, so it never outlives it.
            let spends_cancel = matches!(
                reason,
                TaskWorktreeRemovalReason::OwnerCanceled
                    | TaskWorktreeRemovalReason::Integrated { .. }
            );
            if !dependents.is_empty() {
                // As when retirement finds it needed, a confirmed cancel
                // covers this attempt only.
                if spends_cancel {
                    ledger.forget_cancel(&row.id);
                }
                if let Some(merged) = &mut merged {
                    let needed = Ok(TaskWorktreeRemoval::Needed(dependents));
                    Self::settle_merged_node(services, merged, &reason, &needed).await;
                }
                continue;
            }
            let branch = row.id.branch();
            let removal =
                Self::remove_task_worktree(services, &row.id, reason.clone(), &check).await;
            // A confirmed cancel covers one attempt only, a busy one too: a
            // node still working there keeps its changes for `d`.
            if spends_cancel {
                ledger.forget_cancel(&row.id);
            }
            if let Some(merged) = &mut merged {
                Self::settle_merged_node(services, merged, &reason, &removal).await;
            }
            let report = match &removal {
                Ok(TaskWorktreeRemoval::Released(work)) => Some(format!(
                    "Released the place of {branch}; {work}, so that stays on disk for you to \
                     keep or delete"
                )),
                Ok(TaskWorktreeRemoval::Restored { ready: true, work }) => Some(format!(
                    "Kept {branch}: its removal was cut off, and {work}. Press d on its node in \
                     the graph view to discard it"
                )),
                Ok(TaskWorktreeRemoval::Restored { ready: false, .. }) => Some(format!(
                    "Agentty finishes the cut-off removal of {branch} on its next pass: what is \
                     left of its folder goes, and its branch stays if it holds commits"
                )),
                Err(error) => Some(format!(
                    "Could not remove {branch}: {error}. Agentty tries again on its next pass; \
                     press d on its node in the graph view to try now"
                )),
                Ok(_) => None,
            };
            if let Some(report) = report {
                Self::report_task_worktree_once(services, session_id, &row.id, &report);
            }
            freed += usize::from(removal.is_ok_and(|removal| removal.frees_place()));
        }
        if freed > 0 {
            services.wake_graphs();
            SessionTaskService::emit_session_updated(
                &services.event_sender(),
                &services.session_update_versions(),
                session_id,
            );
        }

        Ok(freed)
    }

    /// Settles the task worktrees of `session_id` after a cancel the user
    /// did not confirm in the terminal, such as one through the session
    /// API: worktrees that hold nothing go, the others stay with their
    /// records, and the chat says how many stayed and how to discard them.
    pub(crate) async fn keep_unconfirmed_task_worktrees(services: &AppServices, session_id: &str) {
        Self::reconcile_task_worktrees(services, session_id, true).await;
        let kept = services
            .db()
            .task_worktrees()
            .list_task_worktrees(session_id)
            .await
            .map_or(0, |rows| rows.len());
        if kept > 0 {
            // The reducer may already be gone during shutdown.
            let _ = services
                .event_sender()
                .send(AppEvent::SessionWorkflowNoticeUpdated {
                    notice: TranscriptNotice::Worktree.format(format!(
                        "Kept {kept} standalone {} work; to discard one, press d on the node that \
                         owns it in this session's graph view (w) in the terminal",
                        ["worktree that holds", "worktrees that hold"][usize::from(kept != 1)]
                    )),
                    session_id: SessionId::from(session_id),
                });
        }
    }

    /// Shows `report` about worktree `id` in the chat of `session_id`, once
    /// per process for the same report.
    fn report_task_worktree_once(
        services: &AppServices,
        session_id: &str,
        id: &TaskWorktreeId,
        report: &str,
    ) {
        if services
            .task_worktree_ledger
            .first_report(format!("{}:{report}", id.worktree_id))
        {
            // The reducer may already be gone during shutdown.
            let _ = services
                .event_sender()
                .send(AppEvent::SessionWorkflowNoticeUpdated {
                    notice: TranscriptNotice::Worktree.format(report),
                    session_id: SessionId::from(session_id),
                });
        }
    }

    /// Checks that `request` still names the parked owner of its worktree
    /// in the graph whose current `progress` the inspector acted on, and
    /// returns what retiring the worktree must still find.
    ///
    /// # Errors
    /// Refuses a request whose graph changed or whose node does not own the
    /// worktree, and returns database failures.
    pub(crate) async fn discard_check(
        services: &AppServices,
        progress: &ExecutionGraphProgress,
        request: &DiscardTaskWorktreeRequest,
    ) -> Result<TaskWorktreeRetirementCheck, SessionError> {
        let graph = services
            .db()
            .graphs()
            .load_graph(&progress.graph_id, None)
            .await?;
        let owns = graph.iter().flat_map(|graph| &graph.nodes).any(|node| {
            node.id == request.node_id
                && node.parent_id.is_none()
                && node.env_id == EnvId::TaskWorktree(request.worktree.clone())
        });
        if !owns || progress.revision != request.graph.revision {
            return Err(SessionError::Workflow(GRAPH_CHANGED.into()));
        }
        // Nothing in a merged or canceled session runs again, whatever its
        // nodes were doing when it ended.
        if Self::session_has_ended(services, progress.session_id.as_str()).await {
            return Ok(TaskWorktreeRetirementCheck::Unconditional);
        }

        Ok(TaskWorktreeRetirementCheck::OwnerParked {
            execution: progress
                .nodes
                .iter()
                .find(|node| node.node_id == request.node_id)
                .and_then(|node| node.executions.last().cloned()),
        })
    }

    /// Whether session `session_id` merged or was canceled, so none of its
    /// nodes runs again. An unreadable session counts as running.
    pub(crate) async fn session_has_ended(services: &AppServices, session_id: &str) -> bool {
        matches!(
            services.db().sessions().load_session(session_id).await,
            Ok(Some(row)) if matches!(
                row.status.parse::<crate::domain::session::Status>(),
                Ok(crate::domain::session::Status::Done | crate::domain::session::Status::Canceled)
            )
        )
    }

    /// Discards the worktree `request` names in a tracked background task,
    /// so the command that asked returns at once, and reports the outcome
    /// in the chat of `session_id`: through `transcript` when the session
    /// is loaded, else as a passing notice.
    pub(crate) fn spawn_task_worktree_discard(
        services: &AppServices,
        session_id: SessionId,
        (request, check): (DiscardTaskWorktreeRequest, TaskWorktreeRetirementCheck),
        transcript: Option<Arc<Mutex<SessionTranscript>>>,
    ) {
        let discard_services = services.clone();
        services.track_cleanup_task(spawn::spawn_detached(async move {
            let notice =
                Self::discard_task_worktree(&discard_services, &session_id, &request, &check).await;
            match transcript {
                Some(transcript) => {
                    SessionTaskService::append_workflow_notice(
                        &transcript,
                        discard_services.db(),
                        &discard_services.event_sender(),
                        &discard_services.session_update_versions(),
                        &session_id,
                        &notice,
                    )
                    .await;
                }
                None => {
                    let _ = discard_services
                        .event_sender()
                        .send(AppEvent::SessionWorkflowNoticeUpdated { notice, session_id });
                }
            }
        }));
    }

    /// Discards the worktree of the parked owner `request` names, as the
    /// graph inspector's `d` asks: its directory and branch, and what it
    /// holds only when the user typed `discard`. Returns the chat notice of
    /// the outcome.
    async fn discard_task_worktree(
        services: &AppServices,
        session_id: &str,
        request: &DiscardTaskWorktreeRequest,
        check: &TaskWorktreeRetirementCheck,
    ) -> String {
        let branch = request.worktree.branch();
        let reason = TaskWorktreeRemovalReason::Discarded {
            confirmed: request.confirmed,
        };
        let outcome = match Self::remove_task_worktree(services, &request.worktree, reason, check)
            .await
        {
            Ok(TaskWorktreeRemoval::Removed | TaskWorktreeRemoval::Released(_)) => {
                services.wake_graphs();
                let used = services
                    .db()
                    .task_worktrees()
                    .list_task_worktrees(session_id)
                    .await
                    .map_or(0, |rows| rows.len());
                format!(
                    "Discarded {branch} of node {} ({used} of {TASK_WORKTREE_LIMIT} worktrees in \
                     use)",
                    request.node_id
                )
            }
            Ok(TaskWorktreeRemoval::Restored { ready: false, work }) => format!(
                "Kept the branch {branch} because {work}; its folder is gone, and Agentty frees \
                 its place on its next pass, leaving the branch"
            ),
            Ok(TaskWorktreeRemoval::Kept(work) | TaskWorktreeRemoval::Restored { work, .. }) => {
                format!("Kept {branch} because {work}; press d again and type discard to delete it")
            }
            Ok(TaskWorktreeRemoval::Busy) => {
                format!("Kept {branch}: it is in use; discard it once its nodes stop")
            }
            Ok(TaskWorktreeRemoval::Changed) => {
                format!(
                    "Kept {branch}: node {} ran again; inspect it first",
                    request.node_id
                )
            }
            Ok(TaskWorktreeRemoval::Missing) => format!("{branch} is already gone"),
            Ok(TaskWorktreeRemoval::Needed(nodes)) => format!(
                "Kept {branch} while nodes still to run or answer need it: {}; withdraw them or \
                 cancel the graph first",
                nodes.join(", ")
            ),
            Err(error) => format!("Could not discard {branch}: {error}"),
        };

        TranscriptNotice::Worktree.format(outcome)
    }

    /// Reads every graph of `session_id` with its progress.
    ///
    /// # Errors
    /// Returns an error when a graph or its progress cannot be read.
    pub(crate) async fn session_graph_states(
        services: &AppServices,
        session_id: &str,
    ) -> Result<Vec<(ExecutionGraph, ExecutionGraphProgress)>, SessionError> {
        let repository = services.db().graphs();
        let mut states = Vec::new();
        for graph in repository.list_graphs(session_id).await? {
            let progress = repository.progress(&graph.id).await?;
            states.extend(progress.map(|progress| (graph, progress)));
        }

        Ok(states)
    }

    /// What the recorded worktree `row` holds that exists nowhere else, for
    /// the inspector to ask before discarding it. A worktree it cannot read
    /// counts as holding both; removal reads it again either way.
    pub(crate) async fn task_worktree_work(
        services: &AppServices,
        row: &TaskWorktreeRow,
    ) -> TaskWorktreeWork {
        let resources = TaskWorktreeResources::new(services.base_path(), row.id.clone());

        Self::inspect_task_worktree(services, &resources, row)
            .await
            .map_or(
                TaskWorktreeWork {
                    commits: true,
                    uncommitted: true,
                },
                |inspection| inspection.work,
            )
    }

    /// Removes `id` for `reason` once it retires under `check`, waiting up
    /// to `settle` for both Env gates before taking the cleanup lane.
    async fn remove_task_worktree_settling(
        services: &AppServices,
        id: &TaskWorktreeId,
        (reason, check): (TaskWorktreeRemovalReason, &TaskWorktreeRetirementCheck),
        settle: Duration,
    ) -> Result<TaskWorktreeRemoval, SessionError> {
        let resources = checked_resources(services.base_path(), id)?;
        let records = services.db().task_worktrees();
        let Some(_environment) = Self::settled_environment(services, id, settle).await else {
            return Ok(TaskWorktreeRemoval::Busy);
        };
        let lane = services.worktree_cleanup_lane();
        let _removal_turn = lane.lock().await;
        let Some(row) = records.load_task_worktree(id).await? else {
            return Ok(TaskWorktreeRemoval::Missing);
        };
        if !reason.fits(row.state) {
            return Ok(TaskWorktreeRemoval::Changed);
        }
        let inspection = Self::inspect_task_worktree(services, &resources, &row).await?;
        if let Some(work) = inspection.work_kept_by(&reason, &resources.branch) {
            return Self::keep_task_worktree(services, &row, &inspection, (reason, check), work)
                .await;
        }
        if let Some(refusal) = Self::retire(services, id, check).await? {
            return Ok(refusal);
        }
        if let Err(error) = Self::remove_inspected(services, &resources, &inspection).await {
            let Some(work) =
                Self::work_found_during_removal(services, &resources, &inspection).await
            else {
                return Err(error);
            };
            let restored = Self::restore_task_worktree(services, &row, &resources).await?;

            return Ok(TaskWorktreeRemoval::Restored {
                ready: restored == TaskWorktreeState::Ready,
                work,
            });
        }
        records.delete_task_worktree(id).await?;
        Self::remove_worktree_attempt_directories(services, id).await;

        Ok(TaskWorktreeRemoval::Removed)
    }

    /// The work a failed removal of `resources` found that it may not
    /// discard: a branch that moved since `inspection` read it holds new
    /// commits, and a branch another worktree checks out is in use there.
    /// The record then stays, so its place counts it.
    async fn work_found_during_removal(
        services: &AppServices,
        resources: &TaskWorktreeResources,
        inspection: &TaskWorktreeInspection,
    ) -> Option<String> {
        let git_client = services.git_client();
        let branch = &resources.branch;
        let moved = inspection.branch_head.is_some()
            && git_client
                .ref_hash(inspection.repo_root.clone(), format!("refs/heads/{branch}"))
                .await
                .is_ok_and(|head| inspection.branch_head.as_deref() != Some(head.as_str()));
        if moved {
            return Some(format!("its branch `{branch}` gained commits"));
        }
        let checked_out = git_client
            .branch_checked_out_elsewhere(
                inspection.repo_root.clone(),
                branch.clone(),
                resources.folder.clone(),
            )
            .await
            .unwrap_or(false);

        checked_out.then(|| format!("its branch `{branch}` is checked out at another path"))
    }

    /// Puts the record of `row` back into use after a removal stopped: ready
    /// again when its checkout passes the isolation check a ready worktree
    /// needs, being created when it has none, and left being removed, for
    /// `d` to finish, when a checkout fails the check. Returns the state it
    /// now has.
    async fn restore_task_worktree(
        services: &AppServices,
        row: &TaskWorktreeRow,
        resources: &TaskWorktreeResources,
    ) -> Result<TaskWorktreeState, SessionError> {
        let fs_client = services.fs_client();
        let state = if !fs_client.is_file(resources.folder.join(".git")) {
            TaskWorktreeState::Creating
        } else if row.base_commit.is_some()
            && super::isolation::validate_task_worktree(
                fs_client.as_ref(),
                services.git_client().as_ref(),
                &resources.folder,
                &row.id,
            )
            .await
            .is_ok()
        {
            TaskWorktreeState::Ready
        } else {
            return Ok(TaskWorktreeState::Removing);
        };
        services
            .db()
            .task_worktrees()
            .reinstate_task_worktree(&TaskWorktreeRow {
                state,
                ..row.clone()
            })
            .await?;

        Ok(state)
    }

    /// Settles a worktree whose `work` `reason` may not discard: a cut-off
    /// removal goes back into use, the record of an interrupted creation
    /// or an ownerless worktree goes while the work stays on disk, and any
    /// other worktree stays as it is.
    async fn keep_task_worktree(
        services: &AppServices,
        row: &TaskWorktreeRow,
        inspection: &TaskWorktreeInspection,
        (reason, check): (TaskWorktreeRemovalReason, &TaskWorktreeRetirementCheck),
        work: String,
    ) -> Result<TaskWorktreeRemoval, SessionError> {
        let records = services.db().task_worktrees();
        match reason {
            TaskWorktreeRemovalReason::Unfinished => {
                let resources = TaskWorktreeResources::new(services.base_path(), row.id.clone());
                let state = Self::restore_task_worktree(services, row, &resources).await?;

                Ok(TaskWorktreeRemoval::Restored {
                    ready: state != TaskWorktreeState::Creating,
                    work,
                })
            }
            TaskWorktreeRemovalReason::Interrupted | TaskWorktreeRemovalReason::Ownerless
                if inspection.foreign_lock.is_none() =>
            {
                if let Some(refusal) = Self::retire(services, &row.id, check).await? {
                    return Ok(refusal);
                }
                records.delete_task_worktree(&row.id).await?;

                Ok(TaskWorktreeRemoval::Released(work))
            }
            _ => Ok(TaskWorktreeRemoval::Kept(work)),
        }
    }

    /// Retires the record of `id` under `check`, or returns why it stays.
    async fn retire(
        services: &AppServices,
        id: &TaskWorktreeId,
        check: &TaskWorktreeRetirementCheck,
    ) -> Result<Option<TaskWorktreeRemoval>, SessionError> {
        Ok(retirement_refusal(
            services
                .db()
                .task_worktrees()
                .retire_task_worktree(id, check)
                .await?,
        ))
    }

    /// Waits up to `settle` for both Env gates of worktree `id`, which only
    /// a turn still running or settling there can hold, and holds them
    /// while removal runs. Releasing them wakes the graph executors that
    /// found the worktree's Env taken meanwhile, so a node the worktree is
    /// kept for is placed again.
    pub(super) async fn settled_environment(
        services: &AppServices,
        id: &TaskWorktreeId,
        settle: Duration,
    ) -> Option<ag_worker::GraphEnvironmentLease> {
        let env = EnvId::TaskWorktree(id.clone());

        tokio::time::timeout(settle, services.graph_resources.write_environment(&env))
            .await
            .ok()
    }

    /// Reads what the worktree of `resources` holds against `base_commit`,
    /// its recorded base commit: its branch, its folder, Git's lock on its
    /// record, and the commit its checkout is on.
    async fn inspect_task_worktree(
        services: &AppServices,
        resources: &TaskWorktreeResources,
        row: &TaskWorktreeRow,
    ) -> Result<TaskWorktreeInspection, SessionError> {
        let fs_client = services.fs_client();
        let git_client = services.git_client();
        let base_commit = row.base_commit.as_deref();
        let repo_root = Self::task_worktree_repo_root(services, &resources.id).await?;
        let lock = git_client
            .worktree_lock(repo_root.clone(), resources.folder.clone())
            .await?;
        // A lock on a worktree Agentty left being created is the one its
        // interrupted `git worktree add` keeps, whatever its wording.
        let (own_lock, foreign_lock) = match lock {
            WorktreeLock::Unlocked => (false, None),
            WorktreeLock::Locked(_) if row.state == TaskWorktreeState::Creating => (true, None),
            WorktreeLock::Locked(reason) => (false, Some(reason)),
        };
        let branch_head = git_client
            .ref_hash(
                repo_root.clone(),
                format!("refs/heads/{}", resources.branch),
            )
            .await
            .ok();
        let checked_out_elsewhere = git_client
            .branch_checked_out_elsewhere(
                repo_root.clone(),
                resources.branch.clone(),
                resources.folder.clone(),
            )
            .await?;
        let folder = if fs_client.is_symlink(resources.folder.clone()) {
            FolderKind::Entry
        } else if fs_client.is_dir(resources.folder.clone()) {
            FolderKind::Directory
        } else if fs_client.exists(resources.folder.clone()) {
            FolderKind::Entry
        } else {
            FolderKind::Missing
        };
        let checkout =
            folder == FolderKind::Directory && fs_client.is_file(resources.folder.join(".git"));
        // A directory that is no complete checkout may hold anything, so it
        // counts as holding changes.
        let uncommitted = folder == FolderKind::Directory
            && (!checkout
                || !git_client
                    .is_worktree_clean(resources.folder.clone())
                    .await
                    .unwrap_or(false));
        // A checkout on a commit its branch does not point at, such as a
        // detached `HEAD`, holds commits removal would orphan; a `HEAD` that
        // cannot be read counts as one.
        let detached = checkout
            && !git_client
                .head_hash(resources.folder.clone())
                .await
                .is_ok_and(|head| branch_head.as_deref() == Some(head.as_str()));

        Ok(TaskWorktreeInspection {
            work: TaskWorktreeWork {
                commits: detached
                    || branch_head
                        .as_deref()
                        .is_some_and(|head| base_commit != Some(head)),
                uncommitted,
            },
            branch_head,
            checked_out_elsewhere,
            detached,
            folder,
            foreign_lock,
            own_lock,
            repo_root,
        })
    }

    /// Deletes the folder of `resources` without following links, lifts
    /// Agentty's own lock, prunes Git's record, and deletes the branch at
    /// the head the inspection read, which it allowed.
    async fn remove_inspected(
        services: &AppServices,
        resources: &TaskWorktreeResources,
        inspection: &TaskWorktreeInspection,
    ) -> Result<(), SessionError> {
        let fs_client = services.fs_client();
        let git_client = services.git_client();
        match inspection.folder {
            FolderKind::Directory => fs_client.remove_dir_all(resources.folder.clone()).await?,
            FolderKind::Entry => fs_client.remove_file(resources.folder.clone()).await?,
            FolderKind::Missing => {}
        }
        let repo_root = inspection.repo_root.clone();
        if inspection.own_lock {
            git_client
                .unlock_worktree(repo_root.clone(), resources.folder.clone())
                .await?;
        }
        git_client.prune_worktrees(repo_root.clone()).await?;
        // Only the head inspected goes: a commit made since fails this.
        if let Some(head) = inspection.branch_head.clone() {
            git_client
                .delete_branch_at(repo_root, resources.branch.clone(), head)
                .await?;
        }

        Ok(())
    }

    /// Resolves the repository of task worktree `id` from its session's
    /// own worktree, or else its session's project, never from the task
    /// worktree's own folder, whose `.git` could point anywhere.
    async fn task_worktree_repo_root(
        services: &AppServices,
        id: &TaskWorktreeId,
    ) -> Result<PathBuf, SessionError> {
        let session_folder = session_folder(services.base_path(), id.session_id.as_str());
        if services.fs_client().exists(session_folder.join(".git")) {
            return Ok(services.git_client().main_repo_root(session_folder).await?);
        }

        Self::load_session_repo_root(services, id.session_id.as_str()).await
    }
}

/// Why a worktree stays after `retirement`, or `None` when it retired.
fn retirement_refusal(retirement: TaskWorktreeRetirement) -> Option<TaskWorktreeRemoval> {
    match retirement {
        TaskWorktreeRetirement::Retired(_) => None,
        TaskWorktreeRetirement::Busy => Some(TaskWorktreeRemoval::Busy),
        TaskWorktreeRetirement::Changed => Some(TaskWorktreeRemoval::Changed),
        TaskWorktreeRetirement::Missing => Some(TaskWorktreeRemoval::Missing),
        TaskWorktreeRetirement::Needed(nodes) => Some(TaskWorktreeRemoval::Needed(nodes)),
    }
}

/// Places task worktree `id` under `base`, refusing an identifier Agentty
/// never generates, so no derived name can leave the worktree base.
pub(super) fn checked_resources(
    base: &Path,
    id: &TaskWorktreeId,
) -> Result<TaskWorktreeResources, SessionError> {
    let resources = TaskWorktreeResources::new(base, id.clone());
    if !id.is_valid() || resources.folder.parent() != Some(base) {
        return Err(SessionError::Workflow(
            "Refused to remove a task worktree whose identifier Agentty never generates".into(),
        ));
    }

    Ok(resources)
}

/// The progress of the node that owns the worktree of `row` in the
/// session's `graphs`, or `None` for a worktree without an owner or whose
/// owner is in none of them.
pub(super) fn owner_progress<'a>(
    row: &TaskWorktreeRow,
    graphs: &'a [(ExecutionGraph, ExecutionGraphProgress)],
) -> Option<&'a GraphNodeProgress> {
    let owner = row.owner.as_ref()?;
    let (_, progress) = graphs
        .iter()
        .find(|(graph, _)| graph.id == owner.graph_id)?;

    progress
        .nodes
        .iter()
        .find(|node| node.node_id == owner.node_id)
}

/// Why reconciliation removes the recorded worktree `row`, given the
/// session's `graphs` and the confirmations in `ledger`, with what its
/// retirement must still find, or `None` when it stays. Whether unstarted
/// nodes still need a stopped owner's worktree is decided as it retires.
fn removal_reason(
    row: &TaskWorktreeRow,
    graphs: &[(ExecutionGraph, ExecutionGraphProgress)],
    session_ended: bool,
    ledger: &TaskWorktreeLedger,
) -> Option<(TaskWorktreeRemovalReason, TaskWorktreeRetirementCheck)> {
    let unconditional = |reason| Some((reason, TaskWorktreeRetirementCheck::Unconditional));
    match row.state {
        TaskWorktreeState::Removing => return unconditional(TaskWorktreeRemovalReason::Unfinished),
        TaskWorktreeState::Creating => {
            return unconditional(TaskWorktreeRemovalReason::Interrupted);
        }
        TaskWorktreeState::Ready if session_ended => {
            return unconditional(TaskWorktreeRemovalReason::SessionEnded);
        }
        TaskWorktreeState::Ready => {}
    }
    let Some(owner) = owner_progress(row, graphs) else {
        return unconditional(TaskWorktreeRemovalReason::Ownerless);
    };
    let execution = owner.executions.last();
    // Stopping a turn or quitting cancels a running owner too, without the
    // confirmation; only a confirmed cancel of this execution drops its
    // changes.
    let reason = match owner.status {
        GraphNodeStatus::Cancelled
            if execution.is_some_and(|execution| ledger.confirms_cancel(&row.id, execution)) =>
        {
            TaskWorktreeRemovalReason::OwnerCanceled
        }
        GraphNodeStatus::Cancelled
        | GraphNodeStatus::Withdrawn
        | GraphNodeStatus::Failed
        | GraphNodeStatus::Succeeded => TaskWorktreeRemovalReason::OwnerStopped,
        _ => return None,
    };

    Some((
        reason,
        TaskWorktreeRetirementCheck::OwnerParked {
            execution: execution.cloned(),
        },
    ))
}

#[cfg(test)]
#[path = "task_worktree_removal_test.rs"]
pub(super) mod tests;
