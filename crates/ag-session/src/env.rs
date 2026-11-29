//! Execution locations, independent of agent conversations and permissions.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{SessionId, session_branch};

/// Most task worktrees one session may keep at once, including ones still
/// being created or removed, so parallel writers cannot exhaust disk space.
pub const TASK_WORKTREE_LIMIT: usize = 10;

/// Longest worktree identifier a graph may name. Branch and directory names
/// use only its first eight characters.
const TASK_WORKTREE_ID_MAX_LEN: usize = 64;

/// Stable identity and lifecycle owner of an execution environment.
///
/// The existing session worktree is shared by all tasks in that session.
/// Its identity uses the full persisted session ID, never the shortened branch
/// name or a filesystem path. Session setup and cleanup remain authoritative;
/// finishing a task does not release the environment.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum EnvId {
    /// A local worktree owned by one session and shared by its tasks.
    SessionWorktree(SessionId),
    /// A separate local worktree owned by one session for one task's writes.
    TaskWorktree(TaskWorktreeId),
}

impl EnvId {
    /// Returns the session that owns, provisions, and cleans up this Env.
    pub fn session_id(&self) -> &SessionId {
        match self {
            Self::SessionWorktree(session_id) => session_id,
            Self::TaskWorktree(worktree) => &worktree.session_id,
        }
    }
}

/// Identity of a task worktree inside its owning session.
///
/// The worktree branches from the base its graph gives it
/// ([`crate::ExecutionGraph::task_worktree_base`]), at a commit the host
/// fixes when it creates the worktree. Its branch and directory names derive
/// from this identity, so cleanup needs no stored path.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct TaskWorktreeId {
    /// Session that owns the worktree and every cleanup decision.
    pub session_id: SessionId,
    /// Identifier unique within the owning session.
    pub worktree_id: String,
}

impl TaskWorktreeId {
    /// Derives the worktree of top-level node `node_id` of graph `graph_id`
    /// in `session_id`: 16 lowercase hexadecimal characters of the 64-bit
    /// FNV-1a hash of the graph identity, a NUL byte, and the node identity.
    ///
    /// The identifier never contains the model- or user-written text it is
    /// derived from, and the same graph and node always give the same one,
    /// so resolving a proposal again at approval binds the same worktree.
    pub fn for_node(session_id: &SessionId, graph_id: &str, node_id: &str) -> Self {
        const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
        const PRIME: u64 = 0x0100_0000_01b3;
        let hash = graph_id
            .bytes()
            .chain(std::iter::once(0))
            .chain(node_id.bytes())
            .fold(OFFSET_BASIS, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(PRIME)
            });

        Self {
            session_id: session_id.clone(),
            worktree_id: format!("{hash:016x}"),
        }
    }

    /// Whether the worktree identifier may reach Git and the filesystem:
    /// one to 64 ASCII letters, digits, or `-`.
    /// Graphs started through the session API name it themselves, so a
    /// host checks it before deriving any name from it.
    pub fn is_valid(&self) -> bool {
        !self.worktree_id.is_empty()
            && self.worktree_id.len() <= TASK_WORKTREE_ID_MAX_LEN
            && self
                .worktree_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }

    /// Returns the worktree's own branch, distinct from the session branch.
    ///
    /// A `-` suffix rather than a `/` path keeps the name from colliding
    /// with the session branch ref.
    pub fn branch(&self) -> String {
        format!(
            "{}-{}",
            session_branch(&self.session_id),
            Self::short(&self.worktree_id)
        )
    }

    /// Returns the worktree directory name, a sibling of the session's
    /// shortened worktree directory.
    pub fn directory_name(&self) -> String {
        format!(
            "{}-{}",
            Self::short(&self.session_id),
            Self::short(&self.worktree_id)
        )
    }

    /// Shortens an identifier the way session branches and folders do.
    fn short(id: &str) -> &str {
        id.char_indices()
            .nth(8)
            .map_or(id, |(boundary, _)| &id[..boundary])
    }
}

/// Branch a task worktree starts from, as its owner's dependencies decide.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum TaskWorktreeBase {
    /// The session's base branch, for an owner that depends on no work that
    /// changes files.
    BaseBranch,
    /// The session branch, for an owner that depends on a writer in the
    /// session worktree.
    SessionBranch,
    /// The branch of another task worktree, for an owner that depends on
    /// a node working there: the worktrees then stack.
    TaskWorktree(TaskWorktreeId),
}

/// Host-resolved local environment for execution in a session or task
/// worktree.
///
/// Hosts validate the workspace before constructing this value. Resolution
/// neither provisions a checkout nor grants permissions. Paths describe the
/// current host, not durable identity or a security sandbox. Remote
/// execution is not supported.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedEnv {
    /// Validated session or task worktree branch in the shared repository.
    pub branch: String,
    /// Working directory passed to execution, preserving the host's path.
    pub folder: PathBuf,
    /// Stable environment identity and cleanup owner.
    pub id: EnvId,
    /// Canonical main checkout protected by isolation checks, if non-bare.
    pub main_checkout: Option<PathBuf>,
}
