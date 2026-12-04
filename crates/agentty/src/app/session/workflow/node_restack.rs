//! Rebasing node branches whose base moved, after each publishing run of a
//! session: a branch built on another node's branch that pushed a new
//! commit or whose pull request merged, or one whose pull request the forge
//! reports conflicting with the base branch, moves onto its new base, and
//! the next run pushes it under the lease of the commit pushed before,
//! keeping its pull request. A branch whose base merged moves onto the tip of
//! the branch that pull request merged into, and its pull request is then
//! moved onto that branch too, unless the forge already did.
//!
//! [`ag_session::plan_restacks`] decides which branches move and
//! [`ag_session::recover_restack`] how a stored restack ends. Each restack
//! holds its worktree's Env gate for writing from the check before it until
//! the restack is finished, abandoned, or found stuck, and the store records
//! it before the rebase, so a crash at any step leaves what startup needs
//! to end it. A rebase that stops for conflicts is aborted, the branch
//! stays where it was, and the onto commit goes into the pull request's
//! follow-up ledger, so the same move is not tried again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ag_forge::{ForgeRemote, ReviewRequestState};
use ag_session::{
    EnvId, ExecutionGraph, ExecutionGraphProgress, NodePullRequest, NodePullRequestNotice,
    NodePullRequestState, RESTACK_CONFLICT_KEY_PREFIX, RETARGETED_KEY_PREFIX, RestackBase,
    RestackCause, RestackFacts, RestackMerge, RestackPlan, RestackRecovery, RestackRecoveryFacts,
    TaskWorktreeBase, TaskWorktreeId, plan_restacks, recover_restack, restack_conflict_key,
    restack_conflict_wording, restack_stuck_wording, retargeted_key,
};
use ag_store::{
    NODE_FOLLOW_UP_KEYS_MAX, NODE_PUBLISH_PROBLEM_MAX_CHARS, NodeFollowUpLedger,
    TaskWorktreeRestack,
};
use tracing::warn;

use super::node_forge::write_node_notice;
use super::node_publish::NODE_PUBLISH_REMOTE;
use crate::app::execution_graph::EnvironmentLease;
use crate::app::{AppServices, SessionError, SessionManager};
use crate::infra::db::{TaskWorktreeOwner, TaskWorktreeRow, TaskWorktreeState};

impl SessionManager {
    /// Ends the restacks of `session_id` a crash interrupted, then rebases
    /// each settled node branch whose base moved, moves the pull requests of
    /// branches that left a merged base onto their new base, and returns
    /// whether a branch moved, which a publishing run then pushes. A step
    /// that fails is logged and leaves its worktree for the next run.
    pub(crate) async fn restack_node_worktrees(services: &AppServices, session_id: &str) -> bool {
        let mut moved = Self::recover_node_restacks(services, session_id).await;
        let (stage, plans) = match Self::plan_node_restacks(services, session_id).await {
            Ok(Some(planned)) => planned,
            Ok(None) => return moved,
            Err(error) => {
                warn!(session_id, %error, "Planning the restacks of node branches failed");

                return moved;
            }
        };
        for plan in plans {
            match Self::restack_node_worktree(services, &plan).await {
                Ok(finished) => moved |= finished,
                Err(error) => warn!(session_id, %error, "Restacking a node branch failed"),
            }
        }
        Self::retarget_node_pull_requests(services, &stage).await;

        moved
    }

    /// Ends every restack of `session_id` the store still holds, as
    /// [`recover_restack`] decides, each under its worktree's Env gate, and
    /// returns whether one finished. Only a crash leaves one behind, or one
    /// found stuck, which stays until its branch is put back.
    pub(crate) async fn recover_node_restacks(services: &AppServices, session_id: &str) -> bool {
        let rows = match services
            .db()
            .task_worktrees()
            .list_task_worktrees(session_id)
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                warn!(session_id, %error, "Reading the restacks of node branches failed");

                return false;
            }
        };
        let mut finished = false;
        for row in rows.iter().filter(|row| row.restack.is_some()) {
            let Some(_lease) = write_lease(services, &row.id) else {
                continue;
            };
            match Self::settle_restack(services, &row.id).await {
                Ok(recovery) => finished |= recovery == Some(RestackRecovery::Finish),
                Err(error) => warn!(session_id, %error, "Ending a node branch's restack failed"),
            }
        }

        finished
    }

    /// Plans the restacks of `session_id`'s node branches, once the session
    /// may publish, with the stage they were read on, or `None` while it may
    /// not: only branches built on a node that pushed a new commit or whose
    /// pull request merged, or with an open pull request the forge reports
    /// conflicting with its base branch, whose last try onto the same commit
    /// did not conflict.
    async fn plan_node_restacks(
        services: &AppServices,
        session_id: &str,
    ) -> Result<Option<(RestackStage, Vec<RestackPlan>)>, SessionError> {
        let Ok((_, repo_url, remote, _)) =
            Self::session_publish_stage(services, session_id).await?
        else {
            return Ok(None);
        };
        let common_dir = Self::session_common_dir(services, session_id).await?;
        let rows = services
            .db()
            .task_worktrees()
            .list_task_worktrees(session_id)
            .await?;
        let stage = RestackStage {
            common_dir,
            remote,
            repo_url,
            worktrees: rows.iter().map(|row| row.id.clone()).collect(),
        };
        let mut graphs = HashMap::new();
        let mut read = Vec::new();
        for row in rows
            .iter()
            .filter(|row| row.state == TaskWorktreeState::Ready)
        {
            match Self::restack_facts(services, &stage, &mut graphs, row).await {
                Ok(found) => read.extend(found),
                Err(error) => warn!(session_id, %error, "Reading a node branch to restack failed"),
            }
        }
        let records = read
            .iter()
            .filter_map(|(facts, record)| Some((facts.worktree.clone(), record.clone()?)))
            .collect::<HashMap<_, _>>();
        let mut plans = Vec::new();
        // A plan needs a pushed commit, which only a record holds.
        for plan in plan_restacks(&bottom_up(read.into_iter().map(|(facts, _)| facts))) {
            if let Some(record) = records.get(&plan.worktree)
                && Self::is_restack_to_try(services, &plan, record).await?
            {
                plans.push(plan);
            }
        }

        Ok(Some((stage, plans)))
    }

    /// Whether `plan` is one this host takes: a move of a branch whose pull
    /// request `record` is pushed or open, and not onto a commit the last try
    /// conflicted with.
    async fn is_restack_to_try(
        services: &AppServices,
        plan: &RestackPlan,
        record: &NodePullRequest,
    ) -> Result<bool, SessionError> {
        if !matches!(
            record.state,
            NodePullRequestState::Pushed | NodePullRequestState::Open
        ) {
            return Ok(false);
        }
        let ledger = services
            .db()
            .node_pull_requests()
            .load_node_follow_up(&plan.worktree, record.generation)
            .await?
            .unwrap_or_default();

        Ok(!ledger
            .handled_keys
            .contains(&restack_conflict_key(&plan.onto_commit)))
    }

    /// Reads what planning needs about the ready node worktree `row`, with
    /// its latest record, or nothing when its graph or its place in it is
    /// gone. The forge and the base branch's remote tip are read only for a
    /// branch on the base branch that is otherwise settled with an open
    /// pull request.
    async fn restack_facts(
        services: &AppServices,
        stage: &RestackStage,
        graphs: &mut HashMap<String, Option<GraphRead>>,
        row: &TaskWorktreeRow,
    ) -> Result<Option<(RestackFacts, Option<NodePullRequest>)>, SessionError> {
        let (Some(owner), Some(base_commit)) = (&row.owner, &row.base_commit) else {
            return Ok(None);
        };
        if !graphs.contains_key(&owner.graph_id) {
            let read = read_graph(services, owner).await?;
            graphs.insert(owner.graph_id.clone(), read);
        }
        let Some(Some((graph, progress))) = graphs.get(&owner.graph_id) else {
            return Ok(None);
        };
        let Ok(base) = graph.task_worktree_base(&row.id) else {
            return Ok(None);
        };
        let is_settled = graph.worktree_settled(progress, &row.id);
        let record = services
            .db()
            .node_pull_requests()
            .load_node_pull_request(&row.id)
            .await?;
        let folder = Self::task_worktree_folder(services.base_path(), &row.id);
        let git_client = services.git_client();
        let local_head = git_client
            .ref_hash(folder.clone(), branch_ref(&row.id))
            .await?;
        let is_dirty = !git_client.is_worktree_clean(folder.clone()).await?;
        let branch = row.base_ref.clone().unwrap_or_default();
        // A pull request is read for a base's tip only while its branch is
        // settled at the commit pushed last.
        let candidate = record.as_ref().filter(|record| {
            is_settled && !is_dirty && record.pushed_commit.as_deref() == Some(local_head.as_str())
        });
        let base = match base {
            TaskWorktreeBase::TaskWorktree(below) => {
                Self::base_of_node(
                    services,
                    stage,
                    (&row.id, &folder, branch.clone()),
                    below,
                    candidate,
                )
                .await?
            }
            TaskWorktreeBase::BaseBranch => {
                Self::base_of_branch(services, stage, (&row.id, &folder, branch), candidate).await?
            }
            TaskWorktreeBase::SessionBranch => RestackBase::Branch {
                branch,
                has_conflict: false,
                remote_tip: None,
            },
        };
        let facts = RestackFacts {
            base,
            base_commit: base_commit.clone(),
            branch: row.id.branch(),
            is_dirty,
            is_node_running: !is_settled,
            is_restacking: row.restack.is_some(),
            local_head,
            merged_into: record
                .as_ref()
                .filter(|record| record.state == NodePullRequestState::Merged)
                .map(|record| RestackMerge {
                    branch: record.base_branch.clone(),
                    remote_tip: None,
                }),
            pushed_commit: record
                .as_ref()
                .and_then(|record| record.pushed_commit.clone()),
            worktree: row.id.clone(),
        };

        Ok(Some((facts, record)))
    }

    /// Reads the base of a branch built on the node `below`: that node, or,
    /// once its pull request merged, the branch it merged into, whose
    /// remote tip is read only for a pull request that is pushed or open
    /// at the commit pushed last (`candidate`). A branch that moved onto
    /// that branch since is built on it: on the node that branch belongs to
    /// when that node merged in turn, which moves it once more, and
    /// otherwise on a repository branch, which no restack of the merged
    /// node moves again.
    async fn base_of_node(
        services: &AppServices,
        stage: &RestackStage,
        (id, folder, branch): (&TaskWorktreeId, &Path, String),
        below: TaskWorktreeId,
        candidate: Option<&NodePullRequest>,
    ) -> Result<RestackBase, SessionError> {
        let records = services.db().node_pull_requests();
        let merged = records
            .load_node_pull_request(&below)
            .await?
            .filter(|below_record| below_record.state == NodePullRequestState::Merged);
        let Some(mut merged) = merged else {
            return Ok(RestackBase::Node(below));
        };
        let mut merged_node = below;
        // Each node the branch was moved off, walking down to the one whose
        // branch it is built on now.
        while branch != merged_node.branch() {
            let next = match merged.base_worktree.clone() {
                Some(next) if next.branch() == branch => records
                    .load_node_pull_request(&next)
                    .await?
                    .filter(|record| record.state == NodePullRequestState::Merged)
                    .map(|record| (next, record)),
                _ => None,
            };
            let Some((next, record)) = next else {
                return Self::base_of_branch(services, stage, (id, folder, branch), candidate)
                    .await;
            };
            (merged_node, merged) = (next, record);
        }
        let remote_tip = match candidate.filter(|record| {
            matches!(
                record.state,
                NodePullRequestState::Pushed | NodePullRequestState::Open
            )
        }) {
            Some(record) => {
                Self::base_tip(services, stage, (id, folder, &merged.base_branch), record).await?
            }
            None => None,
        };

        Ok(RestackBase::MergedNode {
            below: merged_node,
            merge: RestackMerge {
                branch: merged.base_branch,
                remote_tip,
            },
        })
    }

    /// Reads the base of a branch built on the repository branch `branch`:
    /// the remote tip is read only while the forge reports that its open
    /// pull request, at the commit pushed last (`candidate`), conflicts.
    async fn base_of_branch(
        services: &AppServices,
        stage: &RestackStage,
        (id, folder, branch): (&TaskWorktreeId, &Path, String),
        candidate: Option<&NodePullRequest>,
    ) -> Result<RestackBase, SessionError> {
        let remote_tip = match candidate.filter(|record| record.state == NodePullRequestState::Open)
        {
            Some(record) => {
                Self::conflicting_tip(services, stage, (id, folder, &branch), record).await?
            }
            None => None,
        };

        Ok(RestackBase::Branch {
            has_conflict: remote_tip.is_some(),
            branch,
            remote_tip,
        })
    }

    /// Returns the remote tip of `branch`, as [`Self::base_tip`] reads it,
    /// when the forge reports that `record`'s open pull request, at the
    /// commit pushed last, conflicts with it; `None` otherwise. A forge read
    /// that fails is logged and reports no conflict.
    async fn conflicting_tip(
        services: &AppServices,
        stage: &RestackStage,
        (id, folder, branch): (&TaskWorktreeId, &Path, &str),
        record: &NodePullRequest,
    ) -> Result<Option<String>, SessionError> {
        let checks = services
            .review_request_client()
            .fetch_review_request_checks(
                stage
                    .remote
                    .clone()
                    .with_command_working_directory(folder.to_path_buf()),
                record.display_id.clone().unwrap_or_default(),
            )
            .await;
        let has_conflict = match checks {
            Ok(checks) => {
                checks.has_merge_conflict
                    && record.pushed_commit.as_deref() == Some(checks.head_commit.as_str())
            }
            Err(error) => {
                let error_detail = error.detail_message();
                warn!(error = error_detail, "Reading a node's checks failed");

                false
            }
        };
        if !has_conflict {
            return Ok(None);
        }

        Self::base_tip(services, stage, (id, folder, branch), record).await
    }

    /// Returns the remote tip of `branch`, read from the session's address,
    /// as the worktree `folder` of `id` reaches that address, or `None` when
    /// it reaches another or the remote lacks the branch. The tip is fetched
    /// unless `record`'s follow-up ledger shows a rebase onto it already
    /// stopped for conflicts.
    async fn base_tip(
        services: &AppServices,
        stage: &RestackStage,
        (id, folder, branch): (&TaskWorktreeId, &Path, &str),
        record: &NodePullRequest,
    ) -> Result<Option<String>, SessionError> {
        let git_client = services.git_client();
        let url = git_client
            .remote_url(folder.to_path_buf(), NODE_PUBLISH_REMOTE.to_string())
            .await?;
        if url != stage.repo_url {
            return Ok(None);
        }
        let url = stage.repo_url.clone();

        let Some(tip) = git_client
            .remote_branch_head(stage.common_dir.clone(), url.clone(), branch.to_string())
            .await?
        else {
            return Ok(None);
        };
        // A tip whose rebase already stopped for conflicts is not fetched
        // again: the plan onto it is dropped.
        let ledger = services
            .db()
            .node_pull_requests()
            .load_node_follow_up(id, record.generation)
            .await?
            .unwrap_or_default();
        if ledger.handled_keys.contains(&restack_conflict_key(&tip)) {
            return Ok(Some(tip));
        }

        Ok(git_client
            .fetch_branch_tip(stage.common_dir.clone(), url, branch.to_string())
            .await?)
    }

    /// Rebases the branch `plan` moves, under its worktree's Env gate, after
    /// reading again that it is settled where the plan found it, and
    /// returns whether the restack finished. A gate another holds leaves it
    /// for the next run.
    async fn restack_node_worktree(
        services: &AppServices,
        plan: &RestackPlan,
    ) -> Result<bool, SessionError> {
        let Some(_lease) = write_lease(services, &plan.worktree) else {
            return Ok(false);
        };
        let Some(node_id) = Self::begin_restack(services, plan).await? else {
            return Ok(false);
        };
        let folder = Self::task_worktree_folder(services.base_path(), &plan.worktree);
        let git_client = services.git_client();
        let step = git_client
            .rebase_onto_start(
                folder.clone(),
                plan.onto_commit.clone(),
                plan.from_base.clone(),
            )
            .await;
        let conflicted_files = match &step {
            Ok(ag_git::RebaseStepResult::Completed) => None,
            Ok(ag_git::RebaseStepResult::Conflict { .. }) => Some(
                git_client
                    .list_conflicted_files(folder)
                    .await
                    .as_ref()
                    .map_or(0, Vec::len),
            ),
            Err(error) => {
                warn!(%error, "Rebasing a node branch onto its new base failed");

                None
            }
        };
        let recovery = Self::settle_restack(services, &plan.worktree).await?;
        if let Some(files) = conflicted_files
            && recovery == Some(RestackRecovery::Abandon)
        {
            Self::record_restack_conflict(services, plan, &node_id, files).await?;
        }
        let is_finished = recovery == Some(RestackRecovery::Finish);
        if is_finished && plan.cause == RestackCause::BaseMerged {
            Self::say_rebased_after_merge(services, plan, &node_id).await?;
        }

        Ok(is_finished)
    }

    /// Says in the chat that the branch `plan` moved was rebased onto the
    /// branch its base's pull request merged into.
    async fn say_rebased_after_merge(
        services: &AppServices,
        plan: &RestackPlan,
        node_id: &str,
    ) -> Result<(), SessionError> {
        if let Some(below) = &plan.below
            && let Some(merged) = services
                .db()
                .node_pull_requests()
                .load_node_pull_request(below)
                .await?
            && let Some(notice) = NodePullRequestNotice::of_record(&merged)
        {
            let detail = notice.rebased_after_merge(node_id, &plan.onto_ref);
            write_node_notice(services, &plan.worktree, &detail);
        }

        Ok(())
    }

    /// Moves the open pull request of each ready node worktree that left a
    /// merged base to the branch it is built on now, once per base commit:
    /// the forge's target is read, and changed only when it is another
    /// branch, since the forge may have moved it already. A move the forge
    /// refuses, or a read that fails, is a problem on the record and is tried
    /// again by a later run. Once the pull request is on its new base, the
    /// stack it was in is linked again. A worktree whose step fails is
    /// logged and left for the next run.
    async fn retarget_node_pull_requests(services: &AppServices, stage: &RestackStage) {
        for id in &stage.worktrees {
            if let Err(error) = Self::retarget_node_pull_request(services, stage, id).await {
                warn!(%error, "Moving a node pull request onto its new base failed");
            }
        }
    }

    /// Moves the pull request of the worktree `id` as
    /// [`Self::retarget_node_pull_requests`] does.
    async fn retarget_node_pull_request(
        services: &AppServices,
        stage: &RestackStage,
        id: &TaskWorktreeId,
    ) -> Result<(), SessionError> {
        let row = services
            .db()
            .task_worktrees()
            .load_task_worktree(id)
            .await?;
        let Some((row, owner, base_ref, base_commit)) = row
            .as_ref()
            .filter(|row| row.state == TaskWorktreeState::Ready && row.restack.is_none())
            .and_then(|row| {
                Some((
                    row,
                    row.owner.as_ref()?,
                    row.base_ref.as_ref()?,
                    row.base_commit.as_ref()?,
                ))
            })
        else {
            return Ok(());
        };
        let records = services.db().node_pull_requests();
        let Some(record) = records
            .load_node_pull_request(&row.id)
            .await?
            .filter(|record| record.state == NodePullRequestState::Open)
        else {
            return Ok(());
        };
        let Some((graph, _)) = read_graph(services, owner).await? else {
            return Ok(());
        };
        let Ok(TaskWorktreeBase::TaskWorktree(below)) = graph.task_worktree_base(&row.id) else {
            return Ok(());
        };
        let is_moved_off_merged_base = *base_ref != below.branch()
            && records
                .load_node_pull_request(&below)
                .await?
                .is_some_and(|below| below.state == NodePullRequestState::Merged);
        let key = retargeted_key(base_commit);
        let ledger = records
            .load_node_follow_up(&row.id, record.generation)
            .await?
            .unwrap_or_default();
        if !is_moved_off_merged_base || ledger.handled_keys.contains(&key) {
            return Ok(());
        }

        let forge =
            stage
                .remote
                .clone()
                .with_command_working_directory(Self::task_worktree_folder(
                    services.base_path(),
                    &row.id,
                ));
        let display_id = record.display_id.clone().unwrap_or_default();
        let client = services.review_request_client();
        let moved = match client
            .review_request_head(forge.clone(), display_id.clone())
            .await
        {
            Ok(head) if head.state != ReviewRequestState::Open => return Ok(()),
            Ok(head) if head.target_branch == *base_ref => Ok(()),
            Ok(_) => {
                client
                    .retarget_review_request(forge, display_id, base_ref.clone())
                    .await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = moved {
            let error_detail = error.detail_message();
            warn!(error = error_detail, "Moving a node's pull request failed");
            if let Some(notice) = NodePullRequestNotice::of_record(&record) {
                report_restack(services, &row.id, &notice.retarget_failed(base_ref)).await?;
            }

            return Ok(());
        }
        if let Some(next) = with_latest_key(&ledger, RETARGETED_KEY_PREFIX, &key) {
            let _stored = records
                .record_node_follow_up(&row.id, record.generation, &ledger, &next)
                .await?;
        } else {
            warn!("A node's follow-up ledger is full; its new base is not kept");
        }
        Self::relink_node_stack(services, row.id.session_id.as_str(), (&row.id, base_ref)).await;

        Ok(())
    }

    /// Reads `plan`'s worktree again under its gate and, while it is still
    /// settled where the plan found it, stores the restack, which moves its
    /// base, and returns the node that owns it; `None` changes nothing.
    /// Settled means its record still ready with no restack, every node
    /// there done, nothing uncommitted and no Git operation under way, and
    /// its branch checked out at the commit pushed last for a pull request
    /// that is pushed or open.
    async fn begin_restack(
        services: &AppServices,
        plan: &RestackPlan,
    ) -> Result<Option<String>, SessionError> {
        let id = &plan.worktree;
        let row = services
            .db()
            .task_worktrees()
            .load_task_worktree(id)
            .await?;
        let record = services
            .db()
            .node_pull_requests()
            .load_node_pull_request(id)
            .await?;
        let (Some(row), Some(record)) = (row, record) else {
            return Ok(None);
        };
        let (Some(owner), Some(base_ref), TaskWorktreeState::Ready, None) =
            (&row.owner, &row.base_ref, row.state, &row.restack)
        else {
            return Ok(None);
        };
        let folder = Self::task_worktree_folder(services.base_path(), id);
        let git_client = services.git_client();
        let head = git_client.ref_hash(folder.clone(), branch_ref(id)).await?;
        let is_settled = matches!(
            read_graph(services, owner).await?,
            Some((graph, progress)) if graph.worktree_settled(&progress, id)
        );
        let restack = TaskWorktreeRestack {
            from_commit: head.clone(),
            from_base_ref: base_ref.clone(),
            from_base_commit: plan.from_base.clone(),
        };
        let is_begun = is_settled
            && row.base_commit.as_deref() == Some(plan.from_base.as_str())
            && record.pushed_commit.as_deref() == Some(head.as_str())
            && matches!(
                record.state,
                NodePullRequestState::Pushed | NodePullRequestState::Open
            )
            && git_client.head_hash(folder.clone()).await? == head
            && git_client.is_worktree_clean(folder.clone()).await?
            && git_client.in_progress_operation(folder).await?.is_none()
            && services
                .db()
                .task_worktrees()
                .begin_task_worktree_restack(id, &restack, &plan.onto_ref, &plan.onto_commit)
                .await?;

        Ok(is_begun.then(|| owner.node_id.clone()))
    }

    /// Ends the restack the store holds for `id`, as [`recover_restack`]
    /// decides from the worktree now, and returns how, or `None` when none
    /// is stored. A rebase under way is aborted first, which puts back the
    /// old head, and the worktree is read again; one still under way after
    /// that is stuck. A stuck restack stays stored and says so once.
    async fn settle_restack(
        services: &AppServices,
        id: &TaskWorktreeId,
    ) -> Result<Option<RestackRecovery>, SessionError> {
        let task_worktrees = services.db().task_worktrees();
        let row = task_worktrees.load_task_worktree(id).await?;
        let Some((row, restack)) = row.and_then(|row| Some((row.clone(), row.restack?))) else {
            return Ok(None);
        };
        let restack = &restack;
        let folder = Self::task_worktree_folder(services.base_path(), id);
        let onto = row.base_commit.clone().unwrap_or_default();
        let mut facts = recovery_facts(services, &folder, id, restack, &onto).await?;
        if facts.is_rebase_in_progress {
            // An abort that fails leaves the rebase under way, which the
            // read after it finds stuck and says so.
            if let Err(error) = services.git_client().abort_rebase(folder.clone()).await {
                warn!(%error, "Aborting a node's rebase failed");
            }
            facts = recovery_facts(services, &folder, id, restack, &onto).await?;
        }
        let recovery = if facts.is_rebase_in_progress {
            RestackRecovery::Stuck
        } else {
            recover_restack(&facts)
        };
        match recovery {
            RestackRecovery::Finish => {
                task_worktrees.finish_task_worktree_restack(id).await?;
            }
            RestackRecovery::Abandon => {
                task_worktrees.abandon_task_worktree_restack(id).await?;
            }
            RestackRecovery::Stuck => {
                let node_id = row
                    .owner
                    .as_ref()
                    .map_or("", |owner| owner.node_id.as_str());
                let onto_ref = row.base_ref.as_deref().unwrap_or_default();
                report_restack(services, id, &restack_stuck_wording(node_id, onto_ref)).await?;
            }
        }

        Ok(Some(recovery))
    }

    /// Records that the rebase `plan` started stopped for conflicts in
    /// `files` files: the onto commit in the open pull request's follow-up
    /// ledger, in place of an earlier conflict's, and the problem on the
    /// record, which the chat shows once.
    async fn record_restack_conflict(
        services: &AppServices,
        plan: &RestackPlan,
        node_id: &str,
        files: usize,
    ) -> Result<(), SessionError> {
        let records = services.db().node_pull_requests();
        if let Some(record) = records.load_node_pull_request(&plan.worktree).await?
            && record.state == NodePullRequestState::Open
            && let Some(ledger) = records
                .load_node_follow_up(&plan.worktree, record.generation)
                .await?
        {
            // A full ledger, or one another write moved first, leaves this
            // conflict to be tried again, which only repeats the rebase.
            if let Some(next) = with_latest_key(
                &ledger,
                RESTACK_CONFLICT_KEY_PREFIX,
                &restack_conflict_key(&plan.onto_commit),
            ) {
                let _stored = records
                    .record_node_follow_up(&plan.worktree, record.generation, &ledger, &next)
                    .await?;
            } else {
                warn!("A node's follow-up ledger is full; its conflict is not kept");
            }
        }

        report_restack(
            services,
            &plan.worktree,
            &restack_conflict_wording(node_id, &plan.onto_ref, files),
        )
        .await
    }
}

/// What planning restacks needs about the session: the forge repository,
/// and the address of `origin` and the common Git directory the host
/// recorded.
struct RestackStage {
    common_dir: PathBuf,
    remote: ForgeRemote,
    repo_url: String,
    /// The session's worktrees when planning began.
    worktrees: Vec<TaskWorktreeId>,
}

/// A graph's revision with its progress, as read for one worktree.
pub(super) type GraphRead = (ExecutionGraph, ExecutionGraphProgress);

/// Reads the graph of `owner` at the revision of its progress, or `None`
/// when it is gone.
pub(super) async fn read_graph(
    services: &AppServices,
    owner: &TaskWorktreeOwner,
) -> Result<Option<GraphRead>, SessionError> {
    let graphs = services.db().graphs();
    let Some(progress) = graphs.progress(&owner.graph_id).await? else {
        return Ok(None);
    };
    let graph = graphs
        .load_graph(&owner.graph_id, Some(progress.revision))
        .await?;

    Ok(graph.map(|graph| (graph, progress)))
}

/// Takes the Env gate of the worktree `id` for writing, or `None` while
/// another holds it, for a host step that changes the worktree's branch.
pub(super) fn write_lease(services: &AppServices, id: &TaskWorktreeId) -> Option<EnvironmentLease> {
    let writer = services
        .graph_resources
        .environment(&EnvId::TaskWorktree(id.clone()))
        .try_write_owned()
        .ok();

    writer.map(|writer| EnvironmentLease::from_writer(Some(writer), services.graph_wake.clone()))
}

/// What [`recover_restack`] needs about the worktree `id` in `folder`,
/// whose stored `restack` moves it onto `onto`.
async fn recovery_facts(
    services: &AppServices,
    folder: &Path,
    id: &TaskWorktreeId,
    restack: &TaskWorktreeRestack,
    onto: &str,
) -> Result<RestackRecoveryFacts, SessionError> {
    let git_client = services.git_client();
    let is_rebase_in_progress = git_client
        .in_progress_operation(folder.to_path_buf())
        .await?
        == Some(ag_git::InProgressGitOperation::Rebase);
    let local_head = git_client
        .ref_hash(folder.to_path_buf(), branch_ref(id))
        .await?;
    let head_reaches_onto = git_client
        .is_ancestor(folder.to_path_buf(), onto.to_string(), local_head.clone())
        .await?;

    Ok(RestackRecoveryFacts {
        from_commit: restack.from_commit.clone(),
        head_reaches_onto,
        is_rebase_in_progress,
        local_head,
    })
}

/// Stores `wording` as the problem of `id`'s latest record unless it is
/// merged or closed or already holds it, and then says it in the chat.
async fn report_restack(
    services: &AppServices,
    id: &TaskWorktreeId,
    wording: &str,
) -> Result<(), SessionError> {
    let wording = wording
        .chars()
        .take(NODE_PUBLISH_PROBLEM_MAX_CHARS)
        .collect::<String>();
    let records = services.db().node_pull_requests();
    let record = records.load_node_pull_request(id).await?;
    if let Some(record) = record.filter(|record| {
        !record.state.is_final() && record.problem.as_deref() != Some(wording.as_str())
    }) && records
        .record_node_publish_problem(id, record.generation, Some(wording.clone()))
        .await?
    {
        write_node_notice(services, id, &wording);
    }

    Ok(())
}

/// `ledger` with `key`, which starts with `prefix`, in place of any earlier
/// key that does, since only the latest base is kept; none when the other
/// keys leave no room, as the ledger keeps every key it holds.
fn with_latest_key(
    ledger: &NodeFollowUpLedger,
    prefix: &str,
    key: &str,
) -> Option<NodeFollowUpLedger> {
    let mut next = ledger.clone();
    next.handled_keys.retain(|held| !held.starts_with(prefix));
    if next.handled_keys.len() >= NODE_FOLLOW_UP_KEYS_MAX {
        return None;
    }
    next.handled_keys.push(key.to_string());

    Some(next)
}

/// Orders `facts` bottom up: each worktree after the node worktree its
/// branch is built on, keeping the order of worktrees at the same depth.
fn bottom_up(facts: impl Iterator<Item = RestackFacts>) -> Vec<RestackFacts> {
    let mut facts = facts.collect::<Vec<_>>();
    let below = facts
        .iter()
        .filter_map(|facts| match &facts.base {
            RestackBase::Node(below) => Some((facts.worktree.clone(), below.clone())),
            RestackBase::Branch { .. } | RestackBase::MergedNode { .. } => None,
        })
        .collect::<HashMap<_, _>>();
    let depth = |worktree: &TaskWorktreeId| {
        std::iter::successors(Some(worktree), |worktree| below.get(*worktree))
            .take(below.len() + 1)
            .count()
    };
    facts.sort_by_cached_key(|facts| depth(&facts.worktree));

    facts
}

/// The full name of the branch of the worktree `id`.
pub(super) fn branch_ref(id: &TaskWorktreeId) -> String {
    format!("refs/heads/{}", id.branch())
}

#[cfg(test)]
#[path = "node_restack_test.rs"]
pub(super) mod tests;
