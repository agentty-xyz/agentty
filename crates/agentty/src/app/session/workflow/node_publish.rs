//! What the host finds before publishing the node worktrees of a session,
//! through the stages of [`ag_session::NodePublishCheck`]: the remote's
//! configuration and forge, the user's decision, each worktree, and what
//! its pull request starts from. A worktree found publishable is pushed
//! by [`super::node_push`] in the same hold of its gate.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ag_forge::ForgeRemote;
use ag_session::{
    EnvId, NodePublishBase, NodePublishCheck, NodePublishConsent, NodePublishConsented,
    NodePublishProblem, NodePublishReadiness, NodePublishWait, NodePublishWorktree,
    NodePullRequestState, NodeRemoteRefusal, TaskWorktreeBase, TaskWorktreeId,
};

use super::node_push::ReadyWorktree;
use super::session_folder;
use super::task::is_clean_node_commit_message;
use crate::app::execution_graph::EnvironmentLease;
use crate::app::node_pull_request::{
    NodePublishFound, NodePublishStatus, SessionNodePublishStatus, SessionRemoteRecord,
};
use crate::app::{AppServices, SessionError, SessionManager};
use crate::infra::db::{TaskWorktreeRow, TaskWorktreeState};

/// The remote node branches are pushed to.
pub(super) const NODE_PUBLISH_REMOTE: &str = "origin";

impl SessionManager {
    /// Finds whether the node worktrees of `session_id` may be published,
    /// and pushes each one that may. A read that fails is a wait that says
    /// so, never an earlier status; a worktree `previous` found ready at the
    /// head it still has keeps its history read.
    pub(crate) async fn find_node_publish_status(
        services: &AppServices,
        session_id: &str,
        previous: &SessionNodePublishStatus,
    ) -> NodePublishFound {
        let mut found = NodePublishFound {
            busy: Vec::new(),
            status: SessionNodePublishStatus::default(),
        };
        let stage = match Self::session_publish_stage(services, session_id).await {
            Ok(Ok(stage)) => Ok(stage),
            Ok(Err(held)) => Err(held),
            Err(error) => Err(read_failed(&error, session_id)),
        };
        let (consented, repo_url, remote, identity) = match stage {
            Ok(stage) => stage,
            Err(held) => {
                found.status = SessionNodePublishStatus::Session(held);

                return found;
            }
        };
        let rows = match services
            .db()
            .task_worktrees()
            .list_task_worktrees(session_id)
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                found.status =
                    SessionNodePublishStatus::Session(read_failed(&error.into(), session_id));

                return found;
            }
        };
        let earlier = match previous {
            SessionNodePublishStatus::Worktrees(earlier) => Some(earlier),
            SessionNodePublishStatus::Session(_) => None,
        };
        let mut statuses = HashMap::new();
        for row in rows.iter().filter(|row| row.owner.is_some()) {
            let read_range = earlier
                .and_then(|earlier| earlier.get(&row.id))
                .and_then(|status| match status {
                    NodePublishStatus::Ready {
                        base,
                        head,
                        identity,
                    } => Some((base.as_str(), head.as_str(), identity.as_ref())),
                    NodePublishStatus::Wait(_) | NodePublishStatus::Problem(_) => None,
                });
            let worktree = WorktreeRead {
                consented,
                identity: identity.as_ref(),
                read_range,
                remote: &remote,
                repo_url: &repo_url,
                row,
            };
            let status = match Self::worktree_publish_status(services, &worktree).await {
                Ok(status) => status,
                Err(error) => Some(read_failed(&error, session_id)),
            };
            if let Some(NodePublishStatus::Wait(NodePublishWait::WorktreeBusy)) = status {
                found.busy.push(EnvId::TaskWorktree(row.id.clone()));
            }
            if let Some(status) = status {
                statuses.insert(row.id.clone(), status);
            }
        }
        found.status = SessionNodePublishStatus::Worktrees(statuses);

        found
    }

    /// Goes through the session's stages: the remote must be configured,
    /// on an admitted forge, one Git pushes to, and allowed by the user, and
    /// the host must have recorded it when the session started. Reads the
    /// remote's configuration first and the decision last, and returns the
    /// address the host recorded for the remote, which every push and remote
    /// read names, the forge repository it names, and the identity the decision
    /// allows. The forge repository, and so what the decision covers, comes
    /// from the recorded address, never from the configuration an agent can
    /// write.
    pub(super) async fn session_publish_stage(
        services: &AppServices,
        session_id: &str,
    ) -> Result<Result<SessionStage, NodePublishStatus>, SessionError> {
        let folder = session_folder(services.base_path(), session_id);
        let git_client = services.git_client();
        let refusal = git_client
            .remote_refusal(folder, NODE_PUBLISH_REMOTE.to_string())
            .await?
            .map(node_refusal);
        if refusal == Some(NodeRemoteRefusal::NotConfigured) {
            return Ok(Err(NodePublishStatus::Problem(
                NodePublishProblem::RemoteNotConfigured,
            )));
        }
        let recorded =
            match crate::app::node_pull_request::session_remote_record(services.db(), session_id)
                .await?
            {
                SessionRemoteRecord::Recorded(recorded) => recorded,
                SessionRemoteRecord::Unconfirmed(_) => {
                    return Ok(Err(NodePublishStatus::Problem(
                        NodePublishProblem::RemoteNotConfirmed,
                    )));
                }
                SessionRemoteRecord::Unavailable(_) | SessionRemoteRecord::Unrecorded => {
                    return Ok(Err(NodePublishStatus::Problem(
                        NodePublishProblem::RemoteNotRecorded,
                    )));
                }
            };
        let refusal = refusal.or_else(|| recorded_refusal(&recorded));
        let Ok(remote) = services
            .review_request_client()
            .detect_remote(ag_git::normalize_repo_url(&recorded.fetch_url))
        else {
            return Ok(Err(NodePublishStatus::Wait(
                NodePublishWait::ForgeNotSupported,
            )));
        };
        let on_forge = match NodePublishCheck::forge(Some(remote.forge_kind)) {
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
        let consent =
            NodePublishConsent::of(decision.as_ref(), NODE_PUBLISH_REMOTE, &remote.web_url);

        let identity = decision.and_then(|decision| decision.identity);

        Ok(on_remote
            .consent(consent)
            .map(|consented| (consented, recorded.fetch_url, remote, identity))
            .map_err(NodePublishStatus::Wait))
    }

    /// Returns the status of the node worktree `read.row`, `None` when its
    /// graph is gone, and pushes it when it may be published. A branch whose
    /// commit messages are not in their cleaned form is reworded first, as
    /// [`Self::reword_node_worktree`] decides, in a hold of the Env gate for
    /// writing of its own, and read again once, so the push goes out with the
    /// head that rewording made.
    async fn worktree_publish_status(
        services: &AppServices,
        read: &WorktreeRead<'_>,
    ) -> Result<Option<NodePublishStatus>, SessionError> {
        let status = Self::held_worktree_publish_status(services, read).await?;
        if status
            != Some(NodePublishStatus::Wait(
                NodePublishWait::UncleanCommitMessage,
            ))
        {
            return Ok(status);
        }
        if let Some(wait) =
            Self::reword_node_worktree(services, &read.row.id, read.identity).await?
        {
            return Ok(Some(NodePublishStatus::Wait(wait)));
        }

        Self::held_worktree_publish_status(services, read).await
    }

    /// Returns the status of the node worktree `read.row` as one hold of its
    /// Env gate for reading finds it, and pushes it when it may be published.
    /// That hold covers everything after the record: the settled state, the
    /// worktree, its base, the session's stage read again, and the push, so
    /// the commit pushed is the head that hold read.
    async fn held_worktree_publish_status(
        services: &AppServices,
        read: &WorktreeRead<'_>,
    ) -> Result<Option<NodePublishStatus>, SessionError> {
        let row = read.row;
        let waiting_on = |worktree| {
            Ok(read
                .consented
                .worktree(worktree)
                .err()
                .map(NodePublishStatus::Wait))
        };
        let (Some(owner), Some(base_commit), TaskWorktreeState::Ready) =
            (&row.owner, &row.base_commit, row.state)
        else {
            return waiting_on(NodePublishWorktree::NotReady);
        };
        let env = EnvId::TaskWorktree(row.id.clone());
        let Ok(gate) = services.graph_resources.environment(&env).try_read_owned() else {
            return waiting_on(NodePublishWorktree::Busy);
        };
        let _lease = EnvironmentLease::reader(gate, services.graph_wake.clone());
        // A fixer node resolves the conflicts of a restack that is still
        // stored, and nothing is published before it settles. The wait is
        // no busy gate: the gate is free, so the check would run again at
        // once; the restack settling and the fixer's pass run it again.
        if row.restack.is_some() {
            return waiting_on(NodePublishWorktree::StillWorking);
        }
        let graphs = services.db().graphs();
        let Some(progress) = graphs.progress(&owner.graph_id).await? else {
            return Ok(None);
        };
        let Some(graph) = graphs
            .load_graph(&owner.graph_id, Some(progress.revision))
            .await?
        else {
            return Ok(None);
        };
        if !graph.worktree_settled(&progress, &row.id) {
            return waiting_on(NodePublishWorktree::StillWorking);
        }
        let folder = Self::task_worktree_folder(services.base_path(), &row.id);
        let common_dir = Self::session_common_dir(services, row.id.session_id.as_str()).await?;
        let (worktree, reached) =
            Self::node_worktree_facts(services, read, (folder.clone(), &common_dir), base_commit)
                .await?;
        let (checked, (head, url)) = match (read.consented.worktree(worktree), reached) {
            (Ok(checked), Some(reached)) => (checked, reached),
            (checked, _) => return Ok(checked.err().map(NodePublishStatus::Wait)),
        };
        let base = graph
            .task_worktree_base(&row.id)
            .map_err(|error| SessionError::Workflow(format!("{error:?}")))?;
        let (base_facts, stacked_on) =
            Self::node_base_facts(services, (&base, row), folder.clone(), base_commit).await?;
        if let NodePublishReadiness::Wait(wait) = checked.base(base_facts) {
            return Ok(Some(NodePublishStatus::Wait(wait)));
        }
        // The decision and the remote read again beside the push: a run reads
        // and pushes worktrees one after another, and either can change. The
        // worktree's address and its commits' identity were compared with the
        // ones read first; a decision that moved either is, for this run,
        // none, and the next run reads again.
        match Self::session_publish_stage(services, row.id.session_id.as_str()).await? {
            Err(stopped) => return Ok(Some(stopped)),
            Ok((_, repo_url, _, identity))
                if repo_url != read.repo_url || identity.as_ref() != read.identity =>
            {
                return waiting_on(NodePublishWorktree::OtherRemote);
            }
            Ok(_) => {}
        }
        let ready = ReadyWorktree {
            base,
            base_commit,
            forge: read.remote.clone(),
            folder,
            head,
            owner,
            row,
            url,
            common_dir,
            identity: read.identity.cloned(),
            stacked_on,
        };

        Self::push_node_worktree(services, &ready).await.map(Some)
    }

    /// Reads the worktree in `folder` under its Env gate, in the order of
    /// [`NodePublishWorktree`], and returns what it found with, once
    /// publishable, the head it read and the address the host recorded for
    /// the session's remote. A folder whose `origin` now names any other
    /// address is another remote's, and the push never names what the
    /// folder's configuration says. The history is read by object IDs, from
    /// `base_commit` to the branch's head, unless the last run found that
    /// range ready.
    async fn node_worktree_facts(
        services: &AppServices,
        read: &WorktreeRead<'_>,
        (folder, common_dir): (PathBuf, &Path),
        base_commit: &str,
    ) -> Result<(NodePublishWorktree, Option<(String, String)>), SessionError> {
        let git_client = services.git_client();
        let refusal = git_client
            .remote_refusal(folder.clone(), NODE_PUBLISH_REMOTE.to_string())
            .await?;
        if refusal.is_some() {
            return Ok((NodePublishWorktree::OtherRemote, None));
        }
        let url = git_client
            .remote_url(folder.clone(), NODE_PUBLISH_REMOTE.to_string())
            .await?;
        if url != read.repo_url {
            return Ok((NodePublishWorktree::OtherRemote, None));
        }
        let url = read.repo_url.to_string();
        if !git_client.is_worktree_clean(folder.clone()).await? {
            return Ok((NodePublishWorktree::Uncommitted, None));
        }
        let head = git_client
            .ref_hash(
                folder.clone(),
                format!("refs/heads/{}", read.row.id.branch()),
            )
            .await?;
        if git_client.head_hash(folder.clone()).await? != head {
            return Ok((NodePublishWorktree::OtherBranch, None));
        }
        if git_client.is_shallow_repository(folder.clone()).await? {
            return Ok((NodePublishWorktree::Shallow, None));
        }
        // Objects come only from the repository the host recorded, through
        // no link and no alternate object directory: a push could otherwise
        // carry objects of another repository its tree names.
        let refused = git_client
            .object_store_refusal(folder.clone(), common_dir.to_path_buf())
            .await?;
        if let Some(refusal) = refused {
            return Ok((store_wait(refusal, common_dir), None));
        }
        // A shallow file written after this check cannot shorten the read:
        // it takes each commit's parents from objects it hashed itself. The
        // check gives a shallow repository its own wording.
        if read.read_range == Some((base_commit, head.as_str(), read.identity)) {
            return Ok((NodePublishWorktree::Publishable, Some((head, url))));
        }
        let commits = match git_client
            .read_commit_range(folder, base_commit.to_string(), head.clone())
            .await?
        {
            ag_git::CommitRange::Commits(commits) => commits,
            ag_git::CommitRange::TooManyCommits => {
                return Ok((NodePublishWorktree::TooManyCommits, None));
            }
            ag_git::CommitRange::CommitTooLarge => {
                return Ok((NodePublishWorktree::CommitTooLarge, None));
            }
            ag_git::CommitRange::ReachesBelowBase => {
                return Ok((NodePublishWorktree::ReachesBelowBase, None));
            }
        };
        if commits.is_empty() {
            return Ok((NodePublishWorktree::NoCommits, None));
        }
        let clean = commits.iter().all(|commit| match &commit.message {
            ag_git::CommitMessage::Text(text) => is_clean_node_commit_message(text),
            ag_git::CommitMessage::Opaque => false,
        });
        if !clean {
            return Ok((NodePublishWorktree::UncleanCommitMessage, None));
        }
        // An agent can write the repository's configuration, so only the
        // identity the user allowed may write or commit what is published.
        let by_someone_else = commits.iter().find(|commit| {
            !is_identity(commit.author.as_ref(), read.identity)
                || !is_identity(commit.committer.as_ref(), read.identity)
        });
        if let Some(commit) = by_someone_else {
            return Ok((
                NodePublishWorktree::OtherIdentity {
                    commit: commit.id.clone(),
                },
                None,
            ));
        }

        Ok((NodePublishWorktree::Publishable, Some((head, url))))
    }

    /// Returns the common Git directory the host recorded for the repository
    /// of `session_id`; see
    /// [`crate::app::node_pull_request::session_common_dir`].
    pub(super) async fn session_common_dir(
        services: &AppServices,
        session_id: &str,
    ) -> Result<PathBuf, SessionError> {
        crate::app::node_pull_request::session_common_dir(
            services.db(),
            services.git_client().as_ref(),
            session_id,
        )
        .await
    }

    /// Reads what the pull request of `row`, on `base`, starts from, and the
    /// node worktree its branch is stacked on now.
    async fn node_base_facts(
        services: &AppServices,
        (base, row): (&TaskWorktreeBase, &TaskWorktreeRow),
        folder: PathBuf,
        base_commit: &str,
    ) -> Result<(NodePublishBase, Option<TaskWorktreeId>), SessionError> {
        match base {
            TaskWorktreeBase::BaseBranch => Ok((NodePublishBase::Trunk, None)),
            TaskWorktreeBase::SessionBranch => {
                let published = services
                    .db()
                    .sessions()
                    .load_session_published_commit(row.id.session_id.as_str())
                    .await?;
                // Decided from the commit the host recorded pushing, walked
                // through objects it hashed itself, never from Git's own
                // ancestry answer, which local files can change.
                let holds_base = match published.clone() {
                    Some(published) => {
                        services
                            .git_client()
                            .commit_reaches(folder, base_commit.to_string(), published)
                            .await?
                            == ag_git::CommitReach::Reaches
                    }
                    None => false,
                };

                Ok((
                    NodePublishBase::SessionBranch {
                        published: published.is_some(),
                        holds_base,
                    },
                    None,
                ))
            }
            TaskWorktreeBase::TaskWorktree(dependency) => {
                let record = services
                    .db()
                    .node_pull_requests()
                    .load_node_pull_request(dependency)
                    .await?;
                // A worktree whose base merged and which was moved onto the
                // branch it merged into is built on a branch of the
                // repository, stacked on what the merged one was stacked on.
                if let Some(merged) = record.as_ref().filter(|record| {
                    record.state == NodePullRequestState::Merged
                        && row.base_ref.as_deref() != Some(dependency.branch().as_str())
                }) {
                    return Ok((NodePublishBase::Trunk, merged.base_worktree.clone()));
                }

                Ok((
                    NodePublishBase::Dependency {
                        on_pushed_commit: record.as_ref().is_some_and(|record| {
                            record.pushed_commit.as_deref() == Some(base_commit)
                        }),
                        state: record.map(|record| record.state),
                    },
                    Some(dependency.clone()),
                ))
            }
        }
    }
}

/// The worktree stage of an object store the host refuses, against the
/// common Git directory `common_dir` it recorded.
fn store_wait(refusal: ag_git::ObjectStoreRefusal, common_dir: &Path) -> NodePublishWorktree {
    match refusal {
        ag_git::ObjectStoreRefusal::OtherRepository { found } => {
            NodePublishWorktree::OtherRepository {
                found: found.display().to_string(),
                expected: common_dir.display().to_string(),
            }
        }
        ag_git::ObjectStoreRefusal::LinkedObjects => NodePublishWorktree::LinkedObjects,
        ag_git::ObjectStoreRefusal::LinkedObjectsInfo => NodePublishWorktree::LinkedObjectsInfo,
        ag_git::ObjectStoreRefusal::Alternates => NodePublishWorktree::ObjectAlternates,
        ag_git::ObjectStoreRefusal::HttpAlternates => NodePublishWorktree::HttpObjectAlternates,
    }
}

/// What the session's stages found: the decision allows publishing to the
/// remote at the address the host recorded for it, on the forge repository,
/// under an identity.
type SessionStage = (
    NodePublishConsented,
    String,
    ForgeRemote,
    Option<ag_session::CommitIdentity>,
);

/// Whether `found`, an identity a commit names, is `allowed`.
pub(super) fn is_identity(
    found: Option<&ag_git::CommitIdentity>,
    allowed: Option<&ag_session::CommitIdentity>,
) -> bool {
    found
        .zip(allowed)
        .is_some_and(|(found, allowed)| found.name == allowed.name && found.email == allowed.email)
}

/// One node worktree to read, with what the session's stages found.
struct WorktreeRead<'run> {
    /// The session's decision allows publishing.
    consented: NodePublishConsented,
    /// The identity the decision allows publishing under.
    identity: Option<&'run ag_session::CommitIdentity>,
    /// The base, head, and identity of the range the last run found ready,
    /// whose history needs no new read while the worktree is at both and the
    /// decision allows the same identity.
    read_range: Option<(
        &'run str,
        &'run str,
        Option<&'run ag_session::CommitIdentity>,
    )>,
    /// The forge repository `origin` names.
    remote: &'run ForgeRemote,
    /// The address the host recorded for `origin`, which the push names.
    repo_url: &'run str,
    /// Its record.
    row: &'run TaskWorktreeRow,
}

/// The wait for a read that failed with `error`, which is logged.
fn read_failed(error: &SessionError, session_id: &str) -> NodePublishStatus {
    tracing::warn!(session_id, %error, "Reading what publishing a node worktree needs failed");

    NodePublishStatus::Wait(NodePublishWait::ReadFailed)
}

/// Why the host does not publish to the remote it `recorded`: a node branch
/// goes to one address, so the record must push only where it fetches from.
fn recorded_refusal(recorded: &ag_git::RemoteAddresses) -> Option<NodeRemoteRefusal> {
    match recorded.push_urls.as_slice() {
        [url] if *url == recorded.fetch_url => None,
        [_] => Some(NodeRemoteRefusal::PushUrlDiffers),
        _ => Some(NodeRemoteRefusal::SeveralUrls),
    }
}

/// The publishing refusal `refusal` stands for.
pub(super) fn node_refusal(refusal: ag_git::RemoteRefusal) -> NodeRemoteRefusal {
    match refusal {
        ag_git::RemoteRefusal::NotConfigured => NodeRemoteRefusal::NotConfigured,
        ag_git::RemoteRefusal::PushUrlDiffers => NodeRemoteRefusal::PushUrlDiffers,
        ag_git::RemoteRefusal::SeveralUrls => NodeRemoteRefusal::SeveralUrls,
        ag_git::RemoteRefusal::Mirror => NodeRemoteRefusal::Mirror,
        ag_git::RemoteRefusal::RemoteHelper => NodeRemoteRefusal::RemoteHelper,
        ag_git::RemoteRefusal::UnsafeAddress => NodeRemoteRefusal::UnsafeAddress,
    }
}

#[cfg(test)]
#[path = "node_publish_test.rs"]
pub(super) mod tests;
