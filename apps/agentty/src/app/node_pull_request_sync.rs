//! Background polling of the open pull requests of node worktrees: their
//! state, their checks, and conflicts with the branch they target.
//!
//! The sync orchestrator runs one pass beside each scheduled review-request
//! pass, never a forced one, so refreshes after every turn add no forge
//! reads. A pass reads its targets from the store: the latest record of each
//! worktree of the active page's sessions that is open on a forge. Every
//! target is polled once per round, and a round is split into passes of at
//! most [`NODE_PULL_REQUEST_POLLS_PER_PASS`] forge reads, so many open
//! drafts never flood the forge in one pass. A target whose reading stopped
//! changing drops to the idle cadence, and one whose polls fail backs off,
//! as [`PollSchedule`] decides; a missing or signed-out forge CLI, or
//! [`FAILURES_ENDING_A_PASS`] failed reads, end the pass.
//!
//! The reducer stores what each poll read through [`store_poll`]. Every
//! store write is a compare-and-set, so a slow poll never replaces what a
//! newer read or the publisher wrote, and a pull request merged or closed
//! is recorded, and said in the chat, once across this poll and the
//! publisher's own read.

use std::collections::HashSet;
use std::sync::Arc;

use ag_forge::{
    ForgeKind, ForgeRemote, ReviewRequestAttention, ReviewRequestClient, ReviewRequestError,
};
use ag_session::{
    NodePullRequest, NodePullRequestNotice, NodePullRequestState, TaskWorktreeId, TranscriptNotice,
};
use ag_store::{NODE_PULL_REQUEST_STATUS_MAX_CHARS, NodePublishTransition, NodePullRequestStatus};
use ag_telemetry::{FutureExt as _, Outcome, Span};
use tokio::sync::mpsc;

use crate::app::AppEvent;
use crate::app::poll_schedule::{PollOutcome, PollPolicy, PollSchedule};
use crate::app::sync::{SyncContext, repository_url_of_review_request};
use crate::domain::session::SessionId;
use crate::infra::clock::{Clock, unix_timestamp_seconds};
use crate::infra::db::AppRepositories;

/// Forge reads one pass starts at most; each reads one pull request.
pub(crate) const NODE_PULL_REQUEST_POLLS_PER_PASS: usize = 4;

/// Consecutive failed polls of one pull request after which the chat says
/// so, once.
const FAILURE_NOTICE_THRESHOLD: u32 = 3;

/// Failed reads that end a pass: failing twice in a row likely means the
/// forge itself is failing, such as on a rate limit, so the pass stops
/// rather than try every target.
const FAILURES_ENDING_A_PASS: usize = 2;

/// Pass counts of the node pull requests' poll schedule: idle after three
/// unchanged readings, then polled every fifth pass, about five minutes
/// apart; a failing one is skipped up to seven passes.
const NODE_POLL_POLICY: PollPolicy = PollPolicy {
    idle_after_unchanged: 3,
    idle_interval: 5,
    max_backoff: 7,
};

/// What the host says when the forge shows another commit at the head of a
/// node's pull request than the one the host pushed there last.
const OTHER_HEAD_TEXT: &str = "shows a commit Agentty did not push";

/// Where the sync orchestrator finds the node pull requests of the active
/// page, and the clock that dates each read.
#[derive(Clone)]
pub(crate) struct NodePullRequestSources {
    /// Wall clock that dates each poll.
    pub(crate) clock: Arc<dyn Clock>,
    /// Store holding the node pull request records.
    pub(crate) db: AppRepositories,
    /// The active page's sessions, whose records are polled.
    pub(crate) session_ids: Vec<SessionId>,
}

/// One open node pull request a pass may poll.
#[derive(Clone, Debug, Eq, PartialEq)]
struct NodePullRequestTarget {
    /// Branch the pull request targets.
    base_branch: String,
    /// Its display id, such as `#12`.
    display_id: String,
    /// Forge that hosts it.
    forge_kind: ForgeKind,
    /// The record's generation.
    generation: u32,
    /// Remote branch carrying the node's commits.
    head_branch: String,
    /// Whether the record last showed it as a draft.
    is_draft: bool,
    /// The node that owns the worktree.
    node_id: String,
    /// Commit the host pushed last.
    pushed_commit: Option<String>,
    /// Remote the branch is pushed to.
    remote_name: String,
    /// The host-composed address of the pull request.
    web_url: String,
    /// Worktree whose record it is.
    worktree: TaskWorktreeId,
}

impl NodePullRequestTarget {
    /// The target of `record`, when it is open on a forge.
    fn of_record(record: NodePullRequest) -> Option<Self> {
        if record.state != NodePullRequestState::Open {
            return None;
        }

        Some(Self {
            base_branch: record.base_branch,
            display_id: record.display_id?,
            forge_kind: record.forge_kind?,
            generation: record.generation,
            head_branch: record.head_branch,
            is_draft: record.is_draft,
            node_id: record.node_id,
            pushed_commit: record.pushed_commit,
            remote_name: record.remote_name,
            web_url: record.web_url?,
            worktree: record.worktree,
        })
    }

    /// The key the schedule and the round know the target by.
    fn key(&self) -> TargetKey {
        (self.worktree.clone(), self.generation)
    }
}

/// One generation of one worktree's record.
type TargetKey = (TaskWorktreeId, u32);

/// The checks of an open node pull request, read for the commit the host
/// pushed, which the checks follow-up plans from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NodeChecksReading {
    /// The forge's checks and conflict report for the pushed commit.
    pub(crate) attention: ReviewRequestAttention,
    /// Whether the node's branch and its base were both on the remote, as
    /// far as a conflict made the poll look; `true` without a conflict.
    pub(crate) branches_present: bool,
}

/// What one poll read of a node pull request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NodePullRequestReading {
    /// Its checks, when it is open and the forge's head is the commit the
    /// host pushed.
    pub(crate) checks: Option<NodeChecksReading>,
    /// Whether any check of its head is still queued or running, which
    /// keeps it on the full cadence.
    pub(crate) has_pending_checks: bool,
    /// Whether the forge shows it as a draft.
    pub(crate) is_draft: bool,
    /// Where it stands: open, merged, or closed.
    pub(crate) state: NodePullRequestState,
    /// The host's wording of its checks and conflicts while open, the row
    /// text of the graph view.
    pub(crate) status_summary: Option<String>,
}

/// One poll's reading, for the reducer to store.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NodePullRequestPoll {
    /// Its display id, such as `#12`.
    pub(crate) display_id: String,
    /// Forge that hosts it.
    pub(crate) forge_kind: ForgeKind,
    /// The record's generation the poll read for.
    pub(crate) generation: u32,
    /// Whether the record showed it as a draft when the poll began, which
    /// the merge or close notice names, as the publisher's notice does.
    pub(crate) is_draft: bool,
    /// The node that owns the worktree.
    pub(crate) node_id: String,
    /// Commit the record held as pushed when the poll began.
    pub(crate) pushed_commit: Option<String>,
    /// What the forge showed.
    pub(crate) reading: NodePullRequestReading,
    /// When the read began, in Unix seconds, so a write that lands during
    /// the read is never replaced by it.
    pub(crate) refreshed_at: i64,
    /// Worktree whose record it is.
    pub(crate) worktree: TaskWorktreeId,
}

/// Which branch of a conflicting pull request is missing on the remote.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AbsentBranch {
    /// The branch it targets.
    Base,
    /// The node's own branch.
    Own,
}

/// What an unchanged target repeats: the target and its last reading.
#[derive(PartialEq)]
struct PollFingerprint {
    reading: NodePullRequestReading,
    target: NodePullRequestTarget,
}

/// The node pull request polls of one sync orchestrator, across passes.
pub(crate) struct NodePullRequestPoller {
    /// Index of the next pass.
    pass_index: u64,
    /// Targets the current round already visited.
    round: HashSet<TargetKey>,
    /// Idle cadence and failure backoff of each target.
    schedule: PollSchedule<TargetKey, PollFingerprint>,
}

impl Default for NodePullRequestPoller {
    fn default() -> Self {
        Self {
            pass_index: 0,
            round: HashSet::new(),
            schedule: PollSchedule::new(NODE_POLL_POLICY),
        }
    }
}

impl NodePullRequestPoller {
    /// Runs one pass over the open node pull requests of `context`'s
    /// sessions in one `sync.node_pull_requests` phase, and sends each
    /// reading as [`AppEvent::NodePullRequestPolled`] with the context's
    /// generation.
    ///
    /// Up to [`NODE_PULL_REQUEST_POLLS_PER_PASS`] targets not yet visited in
    /// this round are polled, in a fixed order; a round ends once every
    /// target was visited. Targets in backoff or idle are visited without a
    /// read. The pass stops without recording anything more once
    /// `is_stale` says newer targets were published, after a failure that
    /// every target would meet, such as a signed-out forge CLI, and after
    /// [`FAILURES_ENDING_A_PASS`] failed reads. Returns the phase's outcome.
    pub(crate) async fn run_pass(
        &mut self,
        context: &SyncContext,
        is_stale: impl Fn() -> bool,
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
    ) -> Outcome {
        let Some(sources) = &context.node_pull_requests else {
            return Outcome::Completed;
        };
        let phase = Span::child("sync.node_pull_requests");
        let outcome = self
            .poll_targets(context, sources, &is_stale, app_event_tx)
            .with_context(phase.context())
            .await;
        phase.finish(outcome);

        outcome
    }

    /// Loads the targets of `sources` and polls this pass's share of them.
    async fn poll_targets(
        &mut self,
        context: &SyncContext,
        sources: &NodePullRequestSources,
        is_stale: &impl Fn() -> bool,
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
    ) -> Outcome {
        let pass_index = self.pass_index;
        self.pass_index = self.pass_index.wrapping_add(1);
        let (targets, mut outcome) = load_targets(sources).await;
        if matches!(outcome, Outcome::Completed) {
            let keys = targets
                .iter()
                .map(NodePullRequestTarget::key)
                .collect::<HashSet<_>>();
            self.schedule.retain(|key| keys.contains(key));
            self.round.retain(|key| keys.contains(key));
        }
        if targets
            .iter()
            .all(|target| self.round.contains(&target.key()))
        {
            self.round.clear();
        }

        let mut polls = 0;
        let mut failures = 0;
        for target in &targets {
            if polls == NODE_PULL_REQUEST_POLLS_PER_PASS {
                break;
            }
            let key = target.key();
            if self.round.contains(&key) {
                continue;
            }
            if is_stale() {
                return Outcome::Canceled;
            }
            self.round.insert(key.clone());
            if self.schedule.is_backed_off(&key, pass_index)
                || self.schedule.is_idle(&key, pass_index, |fingerprint| {
                    &fingerprint.target == target
                })
            {
                continue;
            }
            polls += 1;
            let refreshed_at = unix_timestamp_seconds(sources.clock.as_ref());
            let read = poll(context, target).await;
            if is_stale() {
                return Outcome::Canceled;
            }
            match read {
                Ok(reading) => {
                    let has_imminent_change = reading.has_pending_checks;
                    self.schedule.record(
                        &key,
                        pass_index,
                        PollOutcome::Succeeded {
                            fingerprint: PollFingerprint {
                                reading: reading.clone(),
                                target: target.clone(),
                            },
                            has_imminent_change,
                        },
                    );
                    // Fire-and-forget: the reducer may be gone during
                    // shutdown.
                    let _ = app_event_tx.send(AppEvent::NodePullRequestPolled {
                        generation: context.generation,
                        poll: Box::new(NodePullRequestPoll {
                            display_id: target.display_id.clone(),
                            forge_kind: target.forge_kind,
                            generation: target.generation,
                            is_draft: target.is_draft,
                            node_id: target.node_id.clone(),
                            pushed_commit: target.pushed_commit.clone(),
                            reading,
                            refreshed_at,
                            worktree: target.worktree.clone(),
                        }),
                    });
                }
                Err(error) => {
                    outcome = Outcome::Failed;
                    failures += 1;
                    self.record_failure(target, &error, pass_index, app_event_tx);
                    if is_forge_unreachable(&error) || failures == FAILURES_ENDING_A_PASS {
                        break;
                    }
                }
            }
        }

        outcome
    }

    /// Extends `target`'s backoff and, at the notice threshold, says once
    /// in its session's chat that it cannot be read.
    fn record_failure(
        &mut self,
        target: &NodePullRequestTarget,
        error: &ReviewRequestError,
        pass_index: u64,
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
    ) {
        let failures = self
            .schedule
            .record(&target.key(), pass_index, PollOutcome::Failed);
        let detail = error.detail_message();
        tracing::warn!(failures, error = detail, "Node pull request read failed");
        if failures == FAILURE_NOTICE_THRESHOLD {
            let notice = format!(
                "Could not read {} {} of node \"{}\" {failures} times in a row; Agentty keeps \
                 trying less often. Last error: {detail}",
                target.forge_kind.review_request_name(),
                target.display_id,
                target.node_id,
            );
            // Fire-and-forget: the reducer may be gone during shutdown.
            let _ = app_event_tx.send(AppEvent::SessionWorkflowNoticeUpdated {
                notice: TranscriptNotice::PullRequest.format_line(notice),
                session_id: target.worktree.session_id.clone(),
            });
        }
    }
}

/// Loads the open node pull requests of `sources`' sessions, ordered by
/// session and worktree so rounds visit them in a fixed order, with
/// [`Outcome::Failed`] when a session's records could not be read.
async fn load_targets(sources: &NodePullRequestSources) -> (Vec<NodePullRequestTarget>, Outcome) {
    let mut outcome = Outcome::Completed;
    let mut targets = Vec::new();
    for session_id in &sources.session_ids {
        match sources
            .db
            .node_pull_requests()
            .list_node_pull_requests(session_id.as_str())
            .await
        {
            Ok(records) => {
                targets.extend(
                    records
                        .into_iter()
                        .filter_map(NodePullRequestTarget::of_record),
                );
            }
            Err(error) => {
                tracing::warn!(%error, "Loading node pull requests to poll failed");
                outcome = Outcome::Failed;
            }
        }
    }
    targets.sort_by(|left, right| {
        (
            left.worktree.session_id.as_str(),
            &left.worktree.worktree_id,
        )
            .cmp(&(
                right.worktree.session_id.as_str(),
                &right.worktree.worktree_id,
            ))
    });

    (targets, outcome)
}

/// Reads `target` from its forge: its state, and while it is open on the
/// commit the host pushed, its checks and conflicts.
async fn poll(
    context: &SyncContext,
    target: &NodePullRequestTarget,
) -> Result<NodePullRequestReading, ReviewRequestError> {
    let client = context.review_request_client.as_ref();
    let remote = forge_remote(client, target.forge_kind, &target.web_url)?;
    let head = client
        .review_request_head(remote.clone(), target.display_id.clone())
        .await?;
    let state = NodePullRequestState::of_forge(head.state);
    let mut reading = NodePullRequestReading {
        checks: None,
        has_pending_checks: false,
        is_draft: head.is_draft,
        state,
        status_summary: None,
    };
    if state != NodePullRequestState::Open {
        return Ok(reading);
    }
    if target.pushed_commit.as_deref() != Some(head.head_commit.as_str()) {
        reading.status_summary = Some(status_text(&[OTHER_HEAD_TEXT.to_string()], head.is_draft));

        return Ok(reading);
    }
    let checks = client
        .fetch_review_request_checks(remote, target.display_id.clone())
        .await?;
    if checks.head_commit != head.head_commit {
        // Pushed between the two reads: these checks are not the commit's.
        reading.status_summary = Some(status_text(&[OTHER_HEAD_TEXT.to_string()], head.is_draft));

        return Ok(reading);
    }
    let absent = if checks.has_merge_conflict {
        absent_branch(context, target).await
    } else {
        None
    };
    reading.has_pending_checks = checks.has_pending_checks;
    reading.status_summary = Some(status_text(
        &check_facts(&checks, &target.base_branch, absent),
        head.is_draft,
    ));
    reading.checks = Some(NodeChecksReading {
        attention: checks,
        branches_present: absent.is_none(),
    });

    Ok(reading)
}

/// The forge remote of the pull request of `forge_kind` the host stored at
/// `web_url`, read from the address the host composed for it, so a read
/// needs neither its worktree nor its folder's remote.
pub(crate) fn forge_remote(
    client: &dyn ReviewRequestClient,
    forge_kind: ForgeKind,
    web_url: &str,
) -> Result<ForgeRemote, ReviewRequestError> {
    let repository_url =
        repository_url_of_review_request(forge_kind, web_url).ok_or_else(|| {
            ReviewRequestError::OperationFailed {
                forge_kind,
                message: "The stored address names no review request".to_string(),
            }
        })?;

    client.detect_remote(repository_url)
}

/// Which branch of `target` is missing on its remote, when one is, read
/// through the project's checkout from the address the host recorded for the
/// session, never from the checkout's configuration, which an agent can
/// write. A session with no record, or a read that fails, says nothing, so
/// the forge's conflict stands.
async fn absent_branch(
    context: &SyncContext,
    target: &NodePullRequestTarget,
) -> Option<AbsentBranch> {
    let git_client = context.git_client.as_ref();
    let common_dir = git_client
        .repository_common_dir(context.working_dir.clone())
        .await
        .ok()?;
    let sources = context.node_pull_requests.as_ref()?;
    let url = crate::app::node_pull_request::session_remote(
        &sources.db,
        target.worktree.session_id.as_str(),
    )
    .await
    .ok()?
    .fetch_url;
    for (branch, absent) in [
        (&target.base_branch, AbsentBranch::Base),
        (&target.head_branch, AbsentBranch::Own),
    ] {
        let head = git_client
            .remote_branch_head(common_dir.clone(), url.clone(), branch.clone())
            .await
            .ok()?;
        if head.is_none() {
            return Some(absent);
        }
    }

    None
}

/// The host's words for `checks` of a pull request into `base_branch`:
/// a conflict, or the branch missing on the remote in its place, then
/// failed, held, and running checks, and the outcome when none is left.
fn check_facts(
    checks: &ReviewRequestAttention,
    base_branch: &str,
    absent: Option<AbsentBranch>,
) -> Vec<String> {
    let mut facts = Vec::new();
    match absent {
        Some(AbsentBranch::Base) => facts.push(format!("{base_branch} is not on the remote")),
        Some(AbsentBranch::Own) => facts.push("its branch is not on the remote".to_string()),
        None if checks.has_merge_conflict => facts.push(format!("conflicts with {base_branch}")),
        None => {}
    }
    if !checks.failed_checks.is_empty() {
        facts.push(count_text(checks.failed_checks.len(), "failed"));
    }
    if !checks.held_checks.is_empty() {
        facts.push(count_text(checks.held_checks.len(), "held"));
    }
    if checks.has_pending_checks {
        facts.push("checks running".to_string());
    } else if checks.failed_checks.is_empty() && checks.held_checks.is_empty() {
        facts.push(
            if checks.succeeded_check_count > 0 {
                "checks passed"
            } else if checks.has_only_skipped_checks {
                "checks skipped"
            } else {
                "no checks reported"
            }
            .to_string(),
        );
    }

    facts
}

/// `count` checks that ended as `outcome`, such as `2 checks failed`.
fn count_text(count: usize, outcome: &str) -> String {
    let noun = if count == 1 { "check" } else { "checks" };

    format!("{count} {noun} {outcome}")
}

/// The host's words for the checks of a pull request into `base_branch` that
/// has just been marked ready for review, which a poll of it would write:
/// `ready for review, checks passed` once a check succeeded.
pub(crate) fn ready_status_text(checks: &ReviewRequestAttention, base_branch: &str) -> String {
    status_text(&check_facts(checks, base_branch, None), false)
}

/// Joins `facts`, after `ready for review` when the pull request is not a
/// draft, cut to what the store keeps.
fn status_text(facts: &[String], is_draft: bool) -> String {
    let ready = (!is_draft).then(|| "ready for review".to_string());
    let text = ready
        .iter()
        .chain(facts)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");

    text.chars()
        .take(NODE_PULL_REQUEST_STATUS_MAX_CHARS)
        .collect()
}

/// Whether `error` would fail the poll of every target alike, so the pass
/// stops instead of asking the forge again.
fn is_forge_unreachable(error: &ReviewRequestError) -> bool {
    matches!(
        error,
        ReviewRequestError::CliNotInstalled { .. }
            | ReviewRequestError::AuthenticationRequired { .. }
            | ReviewRequestError::HostResolutionFailed { .. }
            | ReviewRequestError::UnsupportedVersion { .. }
    )
}

/// Stores `poll` and returns the chat notice its transition calls for.
///
/// A merged or closed reading finishes the record when it is still open
/// in that generation, and only then is it said, once, whoever saw it
/// first. An open reading is stored only while the record is the latest,
/// open, on the commit the poll compared, and no later read was stored,
/// all checked in the store's one write. A store failure is logged and
/// stores nothing; the next poll reads again.
pub(crate) async fn store_poll(db: &AppRepositories, poll: &NodePullRequestPoll) -> Option<String> {
    let records = db.node_pull_requests();
    let reading = &poll.reading;
    if reading.state.is_final() {
        let finished = records
            .record_node_pull_request_finished(&poll.worktree, poll.generation, reading.state)
            .await;
        return match finished {
            Ok(NodePublishTransition::Applied) => {
                let notice = NodePullRequestNotice {
                    display_id: &poll.display_id,
                    forge: poll.forge_kind,
                    is_draft: poll.is_draft,
                    node: &poll.node_id,
                };
                let merged = reading.state == NodePullRequestState::Merged;

                Some(TranscriptNotice::PullRequest.format(notice.finished(merged)))
            }
            Ok(NodePublishTransition::Refused(_)) => None,
            Err(error) => {
                tracing::warn!(%error, "Recording a node's finished pull request failed");

                None
            }
        };
    }

    let status = NodePullRequestStatus {
        is_draft: reading.is_draft,
        pushed_commit: poll.pushed_commit.clone(),
        refreshed_at: poll.refreshed_at,
        status_summary: reading.status_summary.clone(),
    };
    if let Err(error) = records
        .record_node_pull_request_status(&poll.worktree, poll.generation, &status)
        .await
    {
        tracing::warn!(%error, "Recording a node's pull request status failed");
    }

    None
}

#[cfg(test)]
#[path = "node_pull_request_sync_test.rs"]
mod tests;

#[cfg(test)]
#[path = "node_pull_request_sync_test_support_test.rs"]
pub(crate) mod test_support;
