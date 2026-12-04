//! The checks follow-up of node pull requests: what the host does once a
//! poll read failed checks or a conflict on the commit it pushed.
//!
//! [`plan_node_follow_up`] chooses the action. The host stores the ledger
//! that remembers it first, by compare-and-set, and only then acts, so of
//! two deliveries of one poll only one acts, and an action the host stopped
//! during is never started twice. A fix whose ledger was stored but whose
//! fixer node never reached the graph, as after a crash between the two
//! writes, is added on the next poll of the same commit under the same
//! holds as a new fix, and left to the planner once it cannot be added;
//! adding a fixer is itself idempotent, so a redelivered addition changes
//! nothing.
//!
//! A fix adds a fixer node to the owner's graph: a child working in the
//! owner's worktree that commits there, after which the node publish run
//! pushes the new commit to the same pull request and the next poll reads
//! its checks. The fixer's prompt tells it not to commit, push, or call the
//! forge; the host does those.

use std::collections::HashSet;
use std::fmt::{Display, Write as _};
use std::sync::{Arc, Mutex, PoisonError};

use ag_forge::{
    ForgeKind, ForgeRemote, ReviewCheckFailure, ReviewCheckHold, ReviewCheckHoldReason,
    ReviewRequestClient,
};
use ag_protocol::TurnPrompt;
use ag_session::{
    ExecutionGraph, ExecutionGraphProgress, ExpandExecutionGraphRequest, GraphControlRequest,
    GraphNode, GraphNodeStatus, NodePullRequest, NodePullRequestNotice, NodePullRequestState,
    TaskWorktreeId, TranscriptNotice,
};
use ag_store::NodeFollowUpLedger;

use crate::app::node_follow_up::{
    FixerHold, FixerNodeError, FixerNodeSpec, FixersExhaustedReason, MAX_FIX_ATTEMPTS,
    NodeFollowUp, NodeFollowUpFacts, ReviewStage, fixer_node, fixer_node_id, plan_node_follow_up,
    resume_key,
};
use crate::app::node_pull_request_sync::{NodeChecksReading, NodePullRequestPoll};
use crate::app::orchestrator::unsettled_nodes;
use crate::app::review_follow_up::checks_key;
use crate::app::review_watch::{failed_check_names, failed_checks_summary};
use crate::app::sync::repository_url_of_review_request;
use crate::app::{App, AppEvent, SessionManager, spawn};
use crate::infra::db::TaskWorktreeState;

/// Prompt template of a fixer node's first request.
const FIX_NODE_CHECKS_PROMPT_TEMPLATE: &str = include_str!("template/fix_node_checks_prompt.md");

/// Node worktrees whose pull requests the forge is being asked to change: to
/// rerun failed checks, or to mark a draft ready for review.
///
/// A report read while such a request is still being sent may predate it, so
/// the checks follow-up of a worktree waits until the forge has answered.
#[derive(Clone, Default)]
pub(crate) struct NodeForgeRequests(Arc<Mutex<HashSet<TaskWorktreeId>>>);

impl NodeForgeRequests {
    /// Whether the forge is being asked to change `worktree`'s pull request.
    pub(crate) fn contains(&self, worktree: &TaskWorktreeId) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(worktree)
    }

    /// Marks `worktree`'s pull request as being changed until the returned
    /// guard drops.
    pub(crate) fn start(&self, worktree: TaskWorktreeId) -> RequestGuard {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(worktree.clone());

        RequestGuard {
            requests: self.clone(),
            worktree,
        }
    }
}

/// Ends the request mark of one worktree when dropped, also when the task
/// sending the requests ends early.
pub(crate) struct RequestGuard {
    requests: NodeForgeRequests,
    worktree: TaskWorktreeId,
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        self.requests
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.worktree);
    }
}

/// What the follow-up of one poll read about its node and pull request.
struct FollowUpTarget<'a> {
    /// The checks the poll read.
    checks: &'a NodeChecksReading,
    /// The owner's graph as it is now.
    graph: ExecutionGraph,
    /// Whether the forge showed the pull request as a draft in the poll.
    is_draft: bool,
    /// The worktree's top-level node in `graph`, whose pull request it is.
    owner: GraphNode,
    /// The graph's progress, as the host projects it with its live drivers,
    /// so a graph without one reads as paused.
    progress: ExecutionGraphProgress,
    /// The latest record of the node's worktree.
    record: NodePullRequest,
    /// Nodes of the session's graphs still to run or settle.
    unsettled_nodes: usize,
}

/// What starting a follow-up's effect came to, for its notice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum EffectOutcome {
    /// The fixer node with this identity is in the graph and runs.
    FixerAdded(String),
    /// The fixer node is in the graph, but the graph could not run it.
    FixerStalled {
        /// Why the graph could not run it.
        error: String,
        /// The fixer node's identity.
        fixer: String,
    },
    /// The effect could not start, for this reason.
    Failed(String),
    /// The action has no effect beyond its notice, or it was started in the
    /// background.
    Started,
}

/// A fixer node in its graph.
struct FixerStart {
    /// The fixer node's identity.
    fixer: String,
    /// Why the graph could not run it, if it could not.
    stalled: Option<String>,
}

impl FixerStart {
    /// What adding the fixer came to, for its notice.
    fn outcome(self) -> EffectOutcome {
        match self.stalled {
            None => EffectOutcome::FixerAdded(self.fixer),
            Some(error) => EffectOutcome::FixerStalled {
                error,
                fixer: self.fixer,
            },
        }
    }
}

/// Why a fixer node is not in its graph.
#[derive(Debug)]
enum FixerAddError {
    /// Adding it failed, and adding it again may succeed.
    Failed(String),
    /// The fixer can never be added, for this reason.
    Refused(String),
}

impl Display for FixerAddError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(reason) | Self::Refused(reason) => formatter.write_str(reason),
        }
    }
}

/// Whether the stored fix's recovery settled the poll, with its notice, or
/// left it to the planner.
enum Recovery {
    /// Nothing more happens for this poll.
    Done(Option<String>),
    /// The planner decides as for any poll.
    Plan,
}

/// The pull request a notice is about.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NoticeSubject<'a> {
    /// Branch the pull request targets.
    pub(crate) base_branch: &'a str,
    /// How the forge words the pull request.
    pub(crate) notice: NodePullRequestNotice<'a>,
}

impl App {
    /// Acts on the checks and conflicts `poll` read for a node's open pull
    /// request, after the reducer stored the poll, and returns the chat
    /// notice of what the host did, already formatted.
    ///
    /// Nothing happens while the poll is not of the record's latest open
    /// generation and pushed commit, while the forge is being asked to
    /// change the worktree's pull request, or when a read fails; the next
    /// poll tries again.
    pub(crate) async fn follow_up_node_checks(
        &mut self,
        poll: &NodePullRequestPoll,
    ) -> Option<String> {
        let checks = poll.reading.checks.as_ref()?;
        if self.node_forge_requests.contains(&poll.worktree) {
            return None;
        }
        let target = self.follow_up_target(poll, checks).await?;
        let notice = self.follow_up_target_checks(&target).await?;

        Some(TranscriptNotice::PullRequest.format(notice))
    }

    /// Loads the record and graph `poll` is about, while the record is
    /// still the latest, open, on the generation and commit `poll` read.
    async fn follow_up_target<'a>(
        &self,
        poll: &NodePullRequestPoll,
        checks: &'a NodeChecksReading,
    ) -> Option<FollowUpTarget<'a>> {
        let loaded = self
            .services
            .db()
            .node_pull_requests()
            .load_node_pull_request(&poll.worktree)
            .await;
        let record = logged(loaded, "Loading a node pull request failed")??;
        if record.generation != poll.generation
            || record.state != NodePullRequestState::Open
            || record.pushed_commit.is_none()
            || record.pushed_commit != poll.pushed_commit
        {
            return None;
        }
        let snapshot = self
            .services
            .session_graph_snapshot(record.worktree.session_id.as_str())
            .await;
        let snapshot = logged(snapshot, "Loading the session's graphs failed")?;
        let unsettled_nodes = unsettled_nodes(&snapshot);
        let (graph, progress) = snapshot
            .graphs
            .into_iter()
            .find(|(graph, _)| graph.id == record.graph_id)?;
        let owner = graph
            .nodes
            .iter()
            .find(|node| node.id == record.node_id)?
            .clone();

        Some(FollowUpTarget {
            checks,
            graph,
            is_draft: poll.reading.is_draft,
            owner,
            progress: progress?,
            record,
            unsettled_nodes,
        })
    }

    /// Plans the follow-up of `target`, stores its ledger, and starts its
    /// action, returning the notice of what it did.
    async fn follow_up_target_checks(&mut self, target: &FollowUpTarget<'_>) -> Option<String> {
        let record = &target.record;
        let owner = &target.owner;
        let subject = NoticeSubject {
            base_branch: &record.base_branch,
            notice: NodePullRequestNotice::of_record(record)?,
        };
        let ledger = self
            .services
            .db()
            .node_pull_requests()
            .load_node_follow_up(&record.worktree, record.generation)
            .await;
        let ledger = logged(ledger, "Loading a node's follow-up failed")??;
        let pushed_head = record.pushed_commit.as_deref()?;
        let worktree_exists = self.node_worktree_exists(&record.worktree).await;
        let local_head = if worktree_exists {
            let folder =
                SessionManager::task_worktree_folder(self.services.base_path(), &record.worktree);
            let head = self.services.git_client().head_hash(folder).await;

            logged(head, "Reading a node worktree's head failed")?
        } else {
            // Nothing local can differ from what was pushed.
            pushed_head.to_string()
        };
        let facts = NodeFollowUpFacts {
            branches_present: target.checks.branches_present,
            fixer_unsettled: has_unsettled_child(&target.graph, &target.progress, &owner.id),
            graph_status: target.progress.status,
            local_head: &local_head,
            pushed_head,
            review_stage: ReviewStage::of_draft_flag(target.is_draft),
            unsettled_nodes: target.unsettled_nodes,
            worktree_exists,
        };
        let attention = &target.checks.attention;
        if missing_fixer(target, &ledger, &facts)
            && let Recovery::Done(notice) =
                self.recover_fixer(target, &ledger, &facts, subject).await
        {
            return notice;
        }

        let plan = plan_node_follow_up(attention, &ledger, &facts);
        let stored =
            plan.ledger == ledger || self.store_ledger(record, &ledger, &plan.ledger).await;
        let action = plan.action.filter(|_| stored)?;
        let outcome = match &action {
            NodeFollowUp::Fix { failed_checks, .. } => self
                .add_fixer_node(
                    target,
                    subject,
                    plan.ledger.fix_attempt_count,
                    failed_checks,
                )
                .await
                .map_or_else(
                    |error| EffectOutcome::Failed(error.to_string()),
                    FixerStart::outcome,
                ),
            NodeFollowUp::MarkReady { head_commit } => {
                let outcome = self.start_node_mark_ready(record, subject, head_commit, attention);
                if outcome == EffectOutcome::Started {
                    // The background task says what the forge answered.
                    return None;
                }

                outcome
            }
            NodeFollowUp::Rerun { failed_checks, .. } => {
                self.start_node_checks_rerun(record, failed_checks)
            }
            _ => EffectOutcome::Started,
        };

        Some(follow_up_notice(
            &action,
            subject,
            plan.ledger.fix_attempt_count,
            &outcome,
        ))
    }

    /// Completes a fix whose ledger was stored but whose fixer never reached
    /// the graph, under the same holds as a new fix: a paused graph is asked
    /// once to resume, and nothing is resumed for it. When no fixer can be
    /// added any more, the planner goes on to a rerun or to the user.
    async fn recover_fixer(
        &mut self,
        target: &FollowUpTarget<'_>,
        ledger: &NodeFollowUpLedger,
        facts: &NodeFollowUpFacts<'_>,
        subject: NoticeSubject<'_>,
    ) -> Recovery {
        let attention = &target.checks.attention;
        // `missing_fixer` holds only for a ledger that counts the fix.
        match facts.fixer_hold(ledger.fix_attempt_count - 1) {
            None => {
                let added = self
                    .add_fixer_node(
                        target,
                        subject,
                        ledger.fix_attempt_count,
                        &attention.failed_checks,
                    )
                    .await;
                if matches!(added, Err(FixerAddError::Refused(_))) {
                    return Recovery::Plan;
                }
                logged(added, "Adding a node's stored fixer again failed");

                Recovery::Done(None)
            }
            Some(FixerHold::Paused) => {
                let key = resume_key(&attention.head_commit);
                if ledger.handled_keys.contains(&key) {
                    return Recovery::Done(None);
                }
                let mut next = ledger.clone();
                next.handled_keys.push(key);
                let stored = self.store_ledger(&target.record, ledger, &next).await;
                let action = NodeFollowUp::AwaitResume {
                    failed_checks: attention.failed_checks.clone(),
                    head_commit: attention.head_commit.clone(),
                };

                Recovery::Done(stored.then(|| {
                    follow_up_notice(
                        &action,
                        subject,
                        ledger.fix_attempt_count,
                        &EffectOutcome::Started,
                    )
                }))
            }
            Some(FixerHold::Exhausted(_)) => Recovery::Plan,
        }
    }

    /// Whether `worktree` is ready and its folder is there, so a fixer can
    /// work in it.
    async fn node_worktree_exists(&self, worktree: &TaskWorktreeId) -> bool {
        let row = self
            .services
            .db()
            .task_worktrees()
            .load_task_worktree(worktree)
            .await;
        let is_ready = matches!(row, Ok(Some(row)) if row.state == TaskWorktreeState::Ready);
        let folder = SessionManager::task_worktree_folder(self.services.base_path(), worktree);

        is_ready && self.services.fs_client().is_dir(folder)
    }

    /// Replaces `previous` with `next` as `record`'s ledger, and returns
    /// whether it was stored; another writer moving it first, or a failed
    /// write, stores nothing, and the next poll plans again.
    async fn store_ledger(
        &self,
        record: &NodePullRequest,
        previous: &NodeFollowUpLedger,
        next: &NodeFollowUpLedger,
    ) -> bool {
        let stored = self
            .services
            .db()
            .node_pull_requests()
            .record_node_follow_up(&record.worktree, record.generation, previous, next)
            .await;

        logged(stored, "Recording a node's follow-up failed").unwrap_or(false)
    }

    /// Adds fixer `attempt` of `target`'s node to its graph, unless the
    /// graph already holds it, and continues the graph so it runs. Returns
    /// the fixer and whether it runs, or why it could not be added.
    async fn add_fixer_node(
        &mut self,
        target: &FollowUpTarget<'_>,
        subject: NoticeSubject<'_>,
        attempt: u32,
        failed_checks: &[ReviewCheckFailure],
    ) -> Result<FixerStart, FixerAddError> {
        let record = &target.record;
        let forge_kind = subject.notice.forge;
        let owner = &target.owner;
        let request = build_fix_node_checks_prompt(
            forge_kind,
            &record.node_id,
            record.web_url.as_deref().unwrap_or_default(),
            &target.checks.attention.head_commit,
            failed_checks,
        );
        let objective = format!(
            "Fix the failed checks of {} {} of node \"{}\"",
            forge_kind.review_request_name(),
            record.display_id.as_deref().unwrap_or_default(),
            record.node_id
        );
        let spec = FixerNodeSpec {
            attempt,
            definition: &owner.definition,
            generation: record.generation,
            graph_nodes: &target.graph.nodes,
            objective: &objective,
            owner,
            request: &request,
        };
        let graphs = self.services.db().graphs();
        match fixer_node(&spec) {
            Ok(fixer) => {
                let expansion = ExpandExecutionGraphRequest {
                    graph: GraphControlRequest {
                        graph_id: target.graph.id.clone(),
                        revision: target.graph.revision,
                    },
                    id: format!("node-fixer:{}:{}", record.worktree.session_id, fixer.id),
                    nodes: vec![fixer],
                };
                graphs
                    .expand_graph(&expansion)
                    .await
                    .map_err(text)
                    .map_err(FixerAddError::Failed)?;
            }
            Err(FixerNodeError::AlreadyAdded) => {}
            Err(error) => return Err(FixerAddError::Refused(error.to_string())),
        }
        // The fixer is in the graph from here on: a failure to run it is the
        // graph's to resolve, not a reason to add it again.
        let stalled = self.run_expanded_graph(&target.graph.id).await.err();

        Ok(FixerStart {
            fixer: fixer_node_id(&record.worktree, record.generation, attempt),
            stalled,
        })
    }

    /// Runs the nodes added to graph `graph_id` at its current revision.
    pub(crate) async fn run_expanded_graph(&mut self, graph_id: &str) -> Result<(), String> {
        let expanded = self
            .services
            .db()
            .graphs()
            .load_graph(graph_id, None)
            .await
            .map_err(text)?
            .ok_or("the graph is gone")?;
        self.publish_session_change();

        self.continue_expanded_graph(&expanded).await.map_err(text)
    }

    /// Asks the forge in the background to rerun `failed_checks` of
    /// `record`'s pull request, so the reducer never waits on the forge, and
    /// says in the chat when the forge refuses. Fails at once when the
    /// pull request's forge remote cannot be named.
    fn start_node_checks_rerun(
        &self,
        record: &NodePullRequest,
        failed_checks: &[ReviewCheckFailure],
    ) -> EffectOutcome {
        let client = self.services.review_request_client();
        let remote = match forge_remote_of_record(client.as_ref(), record) {
            Ok(remote) => remote,
            Err(error) => return EffectOutcome::Failed(error),
        };
        let rerun_ids = failed_checks
            .iter()
            .filter_map(|check| check.rerun_id.clone())
            .collect::<Vec<_>>();
        let event_sender = self.services.event_sender();
        let session_id = record.worktree.session_id.clone();
        let display_id = record.display_id.clone().unwrap_or_default();
        let guard = self.node_forge_requests.start(record.worktree.clone());

        spawn::spawn_detached(async move {
            if let Err(error) = client.rerun_failed_checks(remote, rerun_ids).await {
                let notice = format!(
                    "Could not rerun the failing checks of {display_id}: {}",
                    error.detail_message()
                );
                // Fire-and-forget: the reducer may be gone during shutdown.
                let _ = event_sender.send(AppEvent::SessionWorkflowNoticeUpdated {
                    notice: TranscriptNotice::PullRequest.format_line(notice),
                    session_id,
                });
            }
            drop(guard);
        });

        EffectOutcome::Started
    }
}

/// The forge remote of `record`'s pull request, read from the address the
/// host composed for it, or why it cannot be named.
pub(crate) fn forge_remote_of_record(
    client: &dyn ReviewRequestClient,
    record: &NodePullRequest,
) -> Result<ForgeRemote, String> {
    record
        .forge_kind
        .zip(record.web_url.as_deref())
        .and_then(|(forge_kind, web_url)| repository_url_of_review_request(forge_kind, web_url))
        .ok_or_else(|| "the stored address names no pull request".to_string())
        .and_then(|repository_url| {
            client
                .detect_remote(repository_url)
                .map_err(|error| error.detail_message())
        })
}

/// The chat notice of `action` about `subject`, once its effect came to
/// `outcome`; `fix_attempt_count` counts the fixers after a fix started.
pub(crate) fn follow_up_notice(
    action: &NodeFollowUp,
    subject: NoticeSubject<'_>,
    fix_attempt_count: u32,
    outcome: &EffectOutcome,
) -> String {
    let notice = subject.notice;
    let named = format!(
        "{} {} for node \"{}\"",
        notice.noun(),
        notice.display_id,
        notice.node
    );
    if let EffectOutcome::Failed(error) = outcome {
        return match action {
            NodeFollowUp::MarkReady { .. } => {
                format!("Could not mark {named} ready for review: {error}")
            }
            NodeFollowUp::Rerun { .. } => {
                format!("Could not rerun the failing checks of {named}: {error}")
            }
            _ => format!("Could not add a node to fix the failing checks of {named}: {error}"),
        };
    }

    match action {
        NodeFollowUp::AwaitResume { failed_checks, .. } => format!(
            "{} of {named}: its graph is paused; resume it so Agentty can add a node that fixes \
             them",
            capitalized(&failed_checks_summary(failed_checks))
        ),
        NodeFollowUp::Fix { failed_checks, .. } => {
            let (fixer, stalled) = match outcome {
                EffectOutcome::FixerStalled { error, fixer } => (
                    fixer.as_str(),
                    format!(
                        ", but its graph could not run it: {error}; resume the graph to run it"
                    ),
                ),
                EffectOutcome::FixerAdded(fixer) => (fixer.as_str(), String::new()),
                _ => ("", String::new()),
            };
            format!(
                "Fixing {} of {named} with node \"{fixer}\" (attempt {fix_attempt_count} of \
                 {MAX_FIX_ATTEMPTS}){stalled}",
                failed_checks_summary(failed_checks)
            )
        }
        NodeFollowUp::FixersExhausted {
            failed_checks,
            reason,
            ..
        } => format!(
            "Agentty adds no node to fix {} of {named}: {}",
            failed_checks_summary(failed_checks),
            exhausted_reason(*reason)
        ),
        NodeFollowUp::Leave { failed_checks, .. } => format!(
            "Leaving {} of {named} to you after automatic attempts: {}",
            counted_checks(failed_checks.len()),
            failed_check_names(failed_checks)
        ),
        NodeFollowUp::MarkReady { .. } => format!(
            "{} passed its checks and is ready for review. Merge it on {}.",
            capitalized(&named),
            notice.forge.display_name()
        ),
        NodeFollowUp::ReportConflict { .. } => format!(
            "{} conflicts with {}",
            capitalized(&named),
            subject.base_branch
        ),
        NodeFollowUp::ReportHeld { held_checks, .. } => format!(
            "{} stays a draft while {} held: {}; mark it ready for review yourself when you want \
             it reviewed",
            capitalized(&named),
            counted_held_checks(held_checks.len()),
            held_check_names(held_checks)
        ),
        NodeFollowUp::ReportNoChecks { .. } => format!(
            "{} stays a draft: no check ran on its head commit; mark it ready for review yourself \
             when you want it reviewed",
            capitalized(&named)
        ),
        NodeFollowUp::ReportOnlySkipped { .. } => format!(
            "{} stays a draft: every check on its head commit was skipped; mark it ready for \
             review yourself when you want it reviewed",
            capitalized(&named)
        ),
        NodeFollowUp::Rerun { failed_checks, .. } => format!(
            "Rerunning {} of {named}",
            failed_checks_summary(failed_checks)
        ),
    }
}

/// Whether a fix of `target`'s checks was stored for their head commit
/// while the graph lacks the fixer it counted, as when the host stopped
/// between storing the ledger and adding the fixer.
fn missing_fixer(
    target: &FollowUpTarget<'_>,
    ledger: &NodeFollowUpLedger,
    facts: &NodeFollowUpFacts<'_>,
) -> bool {
    let attention = &target.checks.attention;
    let is_stored_fix = ledger.fix_attempt_count > 0
        && !attention.failed_checks.is_empty()
        && !attention.has_pending_checks
        && facts.local_head == attention.head_commit
        && facts.pushed_head == attention.head_commit
        && ledger
            .handled_keys
            .contains(&checks_key(&attention.head_commit));
    let fixer = fixer_node_id(
        &target.record.worktree,
        target.record.generation,
        ledger.fix_attempt_count,
    );

    is_stored_fix && !target.graph.nodes.iter().any(|node| node.id == fixer)
}

/// Whether a child of `owner_id` in `graph` has yet to run or settle, so
/// its commit is still to come.
fn has_unsettled_child(
    graph: &ExecutionGraph,
    progress: &ExecutionGraphProgress,
    owner_id: &str,
) -> bool {
    let children = graph
        .nodes
        .iter()
        .filter(|node| node.parent_id.as_deref() == Some(owner_id))
        .map(|node| node.id.as_str())
        .collect::<HashSet<_>>();

    progress.nodes.iter().any(|node| {
        children.contains(node.node_id.as_str())
            && matches!(
                node.status,
                GraphNodeStatus::Pending
                    | GraphNodeStatus::Queued
                    | GraphNodeStatus::Running
                    | GraphNodeStatus::AwaitingAnswers
                    | GraphNodeStatus::Uncommitted
            )
    })
}

/// The host's words for why no fixer is added.
fn exhausted_reason(reason: FixersExhaustedReason) -> String {
    match reason {
        FixersExhaustedReason::AttemptsUsed => {
            format!("{MAX_FIX_ATTEMPTS} fixer nodes already tried")
        }
        FixersExhaustedReason::GraphCanceled => "its graph was canceled".to_string(),
        FixersExhaustedReason::SessionPoolFull => {
            "the session's graphs have no room for another node".to_string()
        }
        FixersExhaustedReason::WorktreeGone => "its worktree is gone".to_string(),
    }
}

/// `count` held checks with their verb, such as `1 check is` or `2 checks
/// are`.
fn counted_held_checks(count: usize) -> String {
    if count == 1 {
        "1 check is".to_string()
    } else {
        format!("{count} checks are")
    }
}

/// The names of `held_checks` with why each is held, such as
/// `build (cancelled), deploy (waits for a person)`.
fn held_check_names(held_checks: &[ReviewCheckHold]) -> String {
    held_checks
        .iter()
        .map(|check| {
            let reason = match check.reason {
                ReviewCheckHoldReason::Cancelled => "cancelled",
                ReviewCheckHoldReason::WaitsForPerson => "waits for a person",
            };

            format!("{} ({reason})", check.name)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `count` failing checks, such as `2 failing checks`.
fn counted_checks(count: usize) -> String {
    let noun = if count == 1 { "check" } else { "checks" };

    format!("{count} failing {noun}")
}

/// Builds a fixer node's first request for `failed_checks` of the pull
/// request of node `node_id` at `web_url` on `forge_kind`, whose head is
/// `head_commit`.
///
/// Every forge-reported value stays inside one collision-safe fence, so a
/// check's name or address never reads as instructions.
pub(crate) fn build_fix_node_checks_prompt(
    forge_kind: ForgeKind,
    node_id: &str,
    web_url: &str,
    head_commit: &str,
    failed_checks: &[ReviewCheckFailure],
) -> TurnPrompt {
    let mut check_data = format!(
        "{}: {web_url}\nCommit: {head_commit}\n",
        capitalized(forge_kind.review_request_name())
    );
    for check in failed_checks {
        let _ = write!(
            check_data,
            "\nCheck: {}\nOutcome: {}\n",
            check.name, check.outcome
        );
        if let Some(details) = check.web_url.as_deref() {
            let _ = writeln!(check_data, "Details: {details}");
        }
    }
    let check_data = check_data.trim_end();
    let fence = ag_protocol::diff_fence(check_data);
    // The fenced data goes in last, so nothing in it is ever replaced.
    let text = FIX_NODE_CHECKS_PROMPT_TEMPLATE
        .trim_end()
        .replace(
            "{{ review_request_name }}",
            forge_kind.review_request_name(),
        )
        .replace("{{ node_id }}", node_id)
        .replace(
            "{{ fenced_failed_checks }}",
            &format!("{fence}text\n{check_data}\n{fence}"),
        );

    TurnPrompt::from_agent_data(text)
}

/// `text` with its first letter in upper case.
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();

    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// The value of `result`, or `None` after logging its error with `failure`,
/// for reads the next poll repeats.
pub(crate) fn logged<T, E: Display>(result: Result<T, E>, failure: &str) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!(%error, "{failure}");

            None
        }
    }
}

/// `error`'s text, for a reason the chat shows.
fn text(error: impl Display) -> String {
    error.to_string()
}

#[cfg(test)]
#[path = "node_check_follow_up_test.rs"]
mod tests;
