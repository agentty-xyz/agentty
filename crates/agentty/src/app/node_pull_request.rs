//! The background run that checks whether the node worktrees of a session
//! may be published and pushes each one that may, one run per session at a
//! time. It keeps what it found in memory; the push is in each worktree's
//! record.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use ag_session::{EnvId, ExecutionGraph, NodePublishProblem, NodePublishWait, TaskWorktreeId};

use crate::app::session::SessionTaskService;
use crate::app::{AppServices, SessionManager, spawn};
use crate::domain::session::SessionId;

/// Why a session whose recorded remote is unconfirmed neither pushes nor
/// fetches.
pub(crate) const REMOTE_NOT_CONFIRMED: &str =
    "its remote is not confirmed yet; confirm the remote first";

/// What the host last found for a node worktree, or for every node
/// worktree of a session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum NodePublishStatus {
    /// It may be published at `head`, the history from `base` to it having
    /// been read and found written and committed by `identity`.
    Ready {
        /// The commit the worktree started from, where the read began.
        base: String,
        /// The head commit whose history was read.
        head: String,
        /// The identity the decision allowed when the history was read.
        identity: Option<ag_session::CommitIdentity>,
    },
    /// It waits for this.
    Wait(NodePublishWait),
    /// The host cannot publish it for this reason.
    Problem(NodePublishProblem),
}

/// What the last run of a session found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SessionNodePublishStatus {
    /// Every node worktree of the session is held back by this, so none was
    /// read.
    Session(NodePublishStatus),
    /// Each node worktree's own status.
    Worktrees(HashMap<TaskWorktreeId, NodePublishStatus>),
}

impl Default for SessionNodePublishStatus {
    fn default() -> Self {
        Self::Worktrees(HashMap::new())
    }
}

/// What one run found, and the Envs whose gate a host step held.
pub(crate) struct NodePublishFound {
    /// Envs of worktrees that wait for their gate, read again once it frees.
    pub(crate) busy: Vec<EnvId>,
    /// What the session's worktrees stand at now.
    pub(crate) status: SessionNodePublishStatus,
}

/// One session's run and what the last run found.
#[derive(Default)]
struct SessionRun {
    /// Whether another run was asked for while one ran.
    again: bool,
    found: SessionNodePublishStatus,
    running: bool,
}

/// The publishing checks of every session, and what each found.
#[derive(Clone, Default)]
pub(crate) struct NodePublishStatuses {
    sessions: Arc<Mutex<HashMap<String, SessionRun>>>,
}

impl NodePublishStatuses {
    /// Starts a run of `session_id` and returns what the last one found, or
    /// returns `None` and has the run in progress go once more.
    fn begin(&self, session_id: &str) -> Option<SessionNodePublishStatus> {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let run = sessions.entry(session_id.to_string()).or_default();
        if run.running {
            run.again = true;

            return None;
        }
        run.running = true;

        Some(run.found.clone())
    }

    /// Stores what a run of `session_id` found and returns whether it runs
    /// again, which it does when asked to meanwhile.
    fn finish(&self, session_id: &str, found: SessionNodePublishStatus) -> bool {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let run = sessions.entry(session_id.to_string()).or_default();
        run.found = found;
        let again = run.again;
        run.again = false;
        run.running = again;

        again
    }
}

/// Ends one run of a session: when the run unwinds before it finishes,
/// its drop stores a failed read, so the session is never left running.
struct RunEnd<'run> {
    session_id: &'run str,
    statuses: Option<&'run NodePublishStatuses>,
}

impl RunEnd<'_> {
    /// Stores `found` and returns whether the session runs again.
    fn finish(mut self, found: SessionNodePublishStatus) -> bool {
        self.statuses
            .take()
            .is_some_and(|statuses| statuses.finish(self.session_id, found))
    }
}

impl Drop for RunEnd<'_> {
    fn drop(&mut self) {
        if let Some(statuses) = self.statuses.take() {
            let failed = NodePublishStatus::Wait(NodePublishWait::ReadFailed);
            statuses.finish(self.session_id, SessionNodePublishStatus::Session(failed));
        }
    }
}

impl AppServices {
    /// Checks again whether each node worktree of `session_id` may be
    /// published, and pushes each one that may, in a tracked background
    /// run; asked while one runs, that run goes once more. Until the user
    /// decides, a run reads the remote's configuration and the decision, and
    /// nothing else.
    pub(crate) fn check_node_publishing(&self, session_id: &str) {
        let Some(mut previous) = self.node_publish_statuses.begin(session_id) else {
            return;
        };
        let services = self.clone();
        let session_id = session_id.to_string();
        self.track_cleanup_task(spawn::spawn_detached(async move {
            loop {
                let run = RunEnd {
                    session_id: &session_id,
                    statuses: Some(&services.node_publish_statuses),
                };
                let NodePublishFound {
                    busy,
                    status: found,
                } = SessionManager::find_node_publish_status(&services, &session_id, &previous)
                    .await;
                for env in busy {
                    services.check_node_publishing_once_free(&session_id, env);
                }
                // A session that may publish links the chains its pull
                // requests opened into stacks, and restacks its node
                // branches whose base moved; a branch that moved goes out in
                // one more run, and frees the merged worktree it was built
                // on, which the merge could not free while it was.
                if matches!(found, SessionNodePublishStatus::Worktrees(_)) {
                    SessionManager::link_node_stacks(&services, &session_id).await;
                    if SessionManager::restack_node_worktrees(&services, &session_id).await {
                        services.free_merged_node_worktrees(&SessionId::from(session_id.clone()));
                        services.check_node_publishing(&session_id);
                    }
                }
                if found != previous {
                    SessionTaskService::emit_session_updated(
                        &services.event_sender(),
                        &services.session_update_versions(),
                        &SessionId::from(session_id.clone()),
                    );
                }
                previous = found.clone();
                if !run.finish(found) {
                    return;
                }
            }
        }));
    }

    /// Checks `session_id` again once a host step lets go of `env`, in a
    /// tracked task of its own, so the run that found the gate taken ends.
    fn check_node_publishing_once_free(&self, session_id: &str, env: EnvId) {
        let services = self.clone();
        let session_id = session_id.to_string();
        self.track_cleanup_task(spawn::spawn_detached(async move {
            drop(
                services
                    .graph_resources
                    .environment(&env)
                    .read_owned()
                    .await,
            );
            services.check_node_publishing(&session_id);
        }));
    }

    /// Starts a publishing check of the session of `graph` after a dispatch
    /// pass settled nodes of it, when one of its nodes has a worktree of its
    /// own.
    pub(super) fn check_graph_node_publishing(&self, graph: &ExecutionGraph) {
        if graph
            .nodes
            .iter()
            .any(|node| matches!(node.env_id, EnvId::TaskWorktree(_)))
        {
            self.check_node_publishing(graph.session_id.as_str());
        }
    }

    /// Frees the worktrees of `session_id` whose pull requests merged, in a
    /// tracked background task, after a poll recorded a merge: each goes
    /// only when its merge proves nothing in it is missing from the forge,
    /// as [`SessionManager::reconcile_task_worktrees`] decides.
    pub(super) fn free_merged_node_worktrees(&self, session_id: &SessionId) {
        let services = self.clone();
        let session_id = session_id.to_string();
        self.track_cleanup_task(spawn::spawn_detached(async move {
            SessionManager::reconcile_task_worktrees(&services, &session_id, false).await;
        }));
    }
}

/// Returns the common Git directory the host recorded for the repository
/// of `session_id`, recording it the first time. The source is the
/// project's path the host stores, the user's own checkout, which agents do
/// not work in, never the session folder, whose `.git` pointer the session's
/// agent can redirect before any node worktree exists. A session older than
/// the record takes it at its first use: trust on first use, after which
/// the first record stands. Node publishing and the session's own pushes and
/// remote reads take their objects from it.
///
/// # Errors
/// Returns an error when the store cannot be read or written, or Git cannot
/// name the project's common directory.
pub(crate) async fn session_common_dir(
    db: &crate::infra::db::AppRepositories,
    git_client: &dyn ag_git::GitClient,
    session_id: &str,
) -> Result<std::path::PathBuf, crate::app::SessionError> {
    let sessions = db.sessions();
    if let Some(recorded) = sessions
        .load_session_repository_common_dir(session_id)
        .await?
    {
        return Ok(std::path::PathBuf::from(recorded));
    }
    let derived = git_client
        .repository_common_dir(session_project_path(db, session_id).await?)
        .await?;
    let recorded = sessions
        .record_session_repository_common_dir(session_id, &derived.to_string_lossy())
        .await?;

    Ok(recorded.map_or(derived, std::path::PathBuf::from))
}

/// What the host holds about the remote of a session, read without writing
/// anything.
///
/// The record is made once, when the session's worktree is made and before
/// any agent works in it; see [`record_session_remote`]. A session that
/// holds none never takes one later from the repository's configuration,
/// which an agent can write. The user confirms the addresses a session
/// recorded, or the project's confirmed remote, in a prompt; see
/// [`crate::app::remote_confirmation`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SessionRemoteRecord {
    /// The addresses recorded when the session started, which the user
    /// confirmed, or which equal the remote the user confirmed for the
    /// project. Only these are fetched from and pushed to.
    Recorded(ag_git::RemoteAddresses),
    /// The addresses recorded when the session started, which the user has
    /// not confirmed: another session's agent may have written them. Nothing
    /// is fetched from or pushed to them until the user confirms them.
    Unconfirmed(ag_git::RemoteAddresses),
    /// The host recorded when the session started why it had no remote to
    /// keep.
    Unavailable(String),
    /// A session older than the record, which has neither a remote nor a
    /// reason.
    Unrecorded,
}

/// Reads what the host recorded about the remote of `session_id`. This
/// never writes: the only record is the one made at the session's start,
/// and only the user confirms it.
///
/// # Errors
/// Returns an error when the store cannot be read.
pub(crate) async fn session_remote_record(
    db: &crate::infra::db::AppRepositories,
    session_id: &str,
) -> Result<SessionRemoteRecord, crate::app::SessionError> {
    Ok(session_remote_confirmation(db, session_id).await?.0)
}

/// Reads the record of `session_id` like [`session_remote_record`], with the
/// time its addresses were confirmed when it is `Recorded`.
///
/// The addresses and their confirmation are two reads: a confirmation that
/// re-points the session between them changes the second, so the addresses
/// count as confirmed only when both reads of the confirmation agree.
async fn session_remote_confirmation(
    db: &crate::infra::db::AppRepositories,
    session_id: &str,
) -> Result<(SessionRemoteRecord, Option<i64>), crate::app::SessionError> {
    let sessions = db.sessions();
    let confirmed_before = sessions
        .load_session_remote_confirmed_at(session_id)
        .await?;
    if let Some(recorded) = sessions.load_session_remote(session_id).await? {
        let addresses = remote_addresses(recorded);
        let confirmed_after = sessions
            .load_session_remote_confirmed_at(session_id)
            .await?;

        return Ok(
            if confirmed_before.is_some() && confirmed_before == confirmed_after {
                (SessionRemoteRecord::Recorded(addresses), confirmed_before)
            } else {
                (SessionRemoteRecord::Unconfirmed(addresses), None)
            },
        );
    }

    Ok((
        sessions
            .load_session_remote_unavailable(session_id)
            .await?
            .map_or(
                SessionRemoteRecord::Unrecorded,
                SessionRemoteRecord::Unavailable,
            ),
        None,
    ))
}

/// Returns the addresses of the `origin` remote the host recorded for
/// `session_id`, the only ones its pushes and remote reads reach, whatever
/// the repository's configuration names later: an agent can write that
/// configuration. They are recorded when the session's worktree is made,
/// before any agent works in it; see [`record_session_remote`]. This only
/// reads: a session without that record is refused, and no address is taken
/// from the project's configuration instead. Every push and fetch of a
/// session takes its address from here, so none reaches an address the user
/// has not confirmed.
///
/// # Errors
/// Returns an error when the store cannot be read, or the session has no
/// confirmed record, with the reason in its words.
pub(crate) async fn session_remote(
    db: &crate::infra::db::AppRepositories,
    session_id: &str,
) -> Result<ag_git::RemoteAddresses, crate::app::SessionError> {
    let unavailable = |reason: &str| {
        crate::app::SessionError::Workflow(format!(
            "Publishing is unavailable for this session: {reason}"
        ))
    };

    match session_remote_record(db, session_id).await? {
        SessionRemoteRecord::Recorded(remote) => Ok(remote),
        SessionRemoteRecord::Unconfirmed(_) => Err(unavailable(REMOTE_NOT_CONFIRMED)),
        SessionRemoteRecord::Unavailable(reason) => Err(unavailable(&reason)),
        SessionRemoteRecord::Unrecorded => Err(unavailable(
            "it started before Agentty recorded its remote, and Agentty does not read the \
             repository's current configuration instead; start a new session to publish",
        )),
    }
}

/// Returns the forge repository address of `session_id`, derived from the
/// fetch address the host recorded for it (see [`session_remote`]), never
/// from what the session folder's configuration names now: the forge CLIs
/// act on this repository.
///
/// # Errors
/// Returns what [`session_remote`] returns.
pub(crate) async fn session_repo_url(
    db: &crate::infra::db::AppRepositories,
    session_id: &str,
) -> Result<String, crate::app::SessionError> {
    let remote = session_remote(db, session_id).await?;

    Ok(ag_git::normalize_repo_url(&remote.fetch_url))
}

/// Returns the addresses of `origin` in the project checkout at `repo_root`,
/// which the sync of its checked-out branch and its background fetch reach.
/// No record of them was taken before any agent worked, and an agent can
/// write the repository's configuration, so an address that reaches this
/// machine, a local path or an SSH address on a loopback host, is refused:
/// a push to it runs that repository's hooks here, and a fetch from it
/// takes in commits an agent made.
///
/// # Errors
/// Returns an error when Git cannot read the addresses, the repository has
/// no `origin`, or one of them reaches this machine.
pub(crate) async fn project_remote(
    git_client: &dyn ag_git::GitClient,
    repo_root: std::path::PathBuf,
) -> Result<ag_git::RemoteAddresses, ag_git::GitError> {
    let Some(found) = git_client.origin_addresses(repo_root).await? else {
        return Err(ag_git::GitError::OutputParse(
            "The project's repository has no `origin` remote".to_string(),
        ));
    };
    if found.reaches_this_machine() {
        return Err(ag_git::GitError::OutputParse(
            "`origin` names a repository on this machine, which Agentty does not reach for the \
             project's own branch"
                .to_string(),
        ));
    }

    Ok(found)
}

/// Records the addresses of `origin` in the repository at `repo_root` as
/// the remote of `session_id`, as its worktree is made and before any agent
/// works in it, so a local path the user's configuration names is kept. This
/// is the only place a session's remote is recorded: no later read or push
/// writes it. A session that holds a record or a reason already, from an
/// earlier attempt or inherited by [`inherit_session_remote`], keeps it and
/// reads nothing.
///
/// The record is confirmed when its addresses equal the remote the user
/// confirmed for the project, and unconfirmed otherwise: another session's
/// agent may have rewritten `origin` before this session started, so the
/// session pushes and fetches nothing until the user confirms the addresses
/// it holds, or takes the project's.
///
/// When nothing is recorded, the reason is stored with the session, so that
/// every publish path can refuse in its words and the session can show it.
/// That is the case for a repository without an `origin`, one whose `origin`
/// is a local path inside `repo_root` or under `worktrees`, where agents of
/// other sessions write, and one whose `origin` Git could not read. The
/// first returns `None`, which is no failure; the others return the notice
/// the session shows.
///
/// # Errors
/// Returns an error when the store cannot be written.
pub(crate) async fn record_session_remote(
    db: &crate::infra::db::AppRepositories,
    git_client: &dyn ag_git::GitClient,
    session_id: &str,
    (repo_root, worktrees): (std::path::PathBuf, &std::path::Path),
) -> Result<Option<String>, crate::app::SessionError> {
    if session_remote_record(db, session_id).await? != SessionRemoteRecord::Unrecorded {
        return Ok(None);
    }
    let agent_writable = [repo_root.as_path(), worktrees];
    let (reason, is_failure) = match git_client.origin_addresses(repo_root.clone()).await {
        Ok(Some(found)) if !found.has_local_path_under(&agent_writable) => {
            let stored = stored_remote(&found);
            let confirmed_at = project_confirmation_of(db, session_id, &stored).await?;
            db.sessions()
                .record_session_remote(session_id, &stored, confirmed_at)
                .await?;

            return Ok(None);
        }
        Ok(Some(_)) => (
            "`origin` names a repository inside the project or Agentty's session folders, where \
             agents write"
                .to_string(),
            true,
        ),
        Ok(None) => ("the repository has no `origin` remote".to_string(), false),
        Err(error) => (
            format!("Agentty could not read `origin` when the session started: {error}"),
            true,
        ),
    };
    db.sessions()
        .record_session_remote_unavailable(session_id, &reason)
        .await?;

    Ok(is_failure.then(|| format!("Publishing is unavailable for this session: {reason}.")))
}

/// Gives the session `session_id`, forked from `source_session_id`, what the
/// source holds about its remote: the same addresses, or the same reason it
/// has none. A fork's worktree is made after the source's agents ran, and
/// the repository's configuration may have changed since, so a fork never
/// takes a record from it.
///
/// # Errors
/// Returns an error when the store cannot be read or written.
pub(crate) async fn inherit_session_remote(
    db: &crate::infra::db::AppRepositories,
    source_session_id: &str,
    session_id: &str,
) -> Result<(), crate::app::SessionError> {
    let sessions = db.sessions();
    let (record, confirmed_at) = session_remote_confirmation(db, source_session_id).await?;
    match record {
        SessionRemoteRecord::Recorded(remote) => {
            sessions
                .record_session_remote(session_id, &stored_remote(&remote), confirmed_at)
                .await?;
        }
        SessionRemoteRecord::Unconfirmed(remote) => {
            sessions
                .record_session_remote(session_id, &stored_remote(&remote), None)
                .await?;
        }
        SessionRemoteRecord::Unavailable(reason) => {
            sessions
                .record_session_remote_unavailable(session_id, &reason)
                .await?;
        }
        SessionRemoteRecord::Unrecorded => {
            sessions
                .record_session_remote_unavailable(
                    session_id,
                    "the session it was forked from started before Agentty recorded its remote",
                )
                .await?;
        }
    }

    Ok(())
}

/// When the user confirmed the project's remote of `session_id`, when its
/// addresses are exactly `remote`: such a session starts confirmed.
async fn project_confirmation_of(
    db: &crate::infra::db::AppRepositories,
    session_id: &str,
    remote: &crate::infra::db::SessionRemote,
) -> Result<Option<i64>, crate::app::SessionError> {
    let Some(project_id) = db.sessions().load_session_project_id(session_id).await? else {
        return Ok(None);
    };

    Ok(db
        .projects()
        .load_project_remote(project_id)
        .await?
        .filter(|project| project.remote == *remote)
        .map(|project| project.confirmed_at))
}

/// The path of the project of `session_id`, the user's own checkout, or an
/// empty path, which Git then fails to read, when it has none.
async fn session_project_path(
    db: &crate::infra::db::AppRepositories,
    session_id: &str,
) -> Result<std::path::PathBuf, crate::app::SessionError> {
    let project = match db.sessions().load_session_project_id(session_id).await? {
        Some(project_id) => db.projects().get_project(project_id).await?,
        None => None,
    };

    Ok(std::path::PathBuf::from(
        project.map_or_else(String::new, |project| project.path),
    ))
}

/// `remote` as the store keeps it.
fn stored_remote(remote: &ag_git::RemoteAddresses) -> crate::infra::db::SessionRemote {
    crate::infra::db::SessionRemote {
        fetch_url: remote.fetch_url.clone(),
        push_urls: remote.push_urls.clone(),
    }
}

/// The addresses the store kept as `remote`.
fn remote_addresses(remote: crate::infra::db::SessionRemote) -> ag_git::RemoteAddresses {
    ag_git::RemoteAddresses {
        fetch_url: remote.fetch_url,
        push_urls: remote.push_urls,
    }
}

#[cfg(test)]
#[path = "node_pull_request_test.rs"]
mod tests;
