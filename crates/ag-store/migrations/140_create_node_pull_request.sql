-- The draft pull request the host opens for one generation of a standalone
-- worktree of a graph node. The record outlives the worktree, so it has no
-- foreign key to `task_worktree`; it disappears with its session. `state`
-- moves only forward: `publishing` once the host decided to push
-- `intended_commit`, `pushed` once the remote branch holds `pushed_commit`,
-- `open`, `merged`, or `closed` once a lookup found the pull request, and
-- from `open` to `merged` or `closed`. A merged or closed generation is
-- final: a retried node keeps its worktree identity, so its next pull
-- request is the next `generation`, which starts with the previous one's
-- `pushed_commit` as what the remote branch is expected to hold. `problem`
-- is the host's wording of why publishing is stuck. `handled_keys`,
-- `fix_attempt_count`, and `restack_onto_*` serve the follow-up of checks
-- and the restacking of dependents.
CREATE TABLE node_pull_request (
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    worktree_id TEXT NOT NULL CHECK (length(trim(worktree_id)) > 0),
    generation INTEGER NOT NULL CHECK (generation >= 1),
    graph_id TEXT NOT NULL CHECK (length(trim(graph_id)) > 0),
    node_id TEXT NOT NULL CHECK (length(trim(node_id)) > 0),
    state TEXT NOT NULL CHECK (
        state IN ('publishing', 'pushed', 'open', 'merged', 'closed')
    ),
    problem TEXT CHECK (problem IS NULL OR length(problem) <= 300),
    remote_name TEXT NOT NULL CHECK (length(trim(remote_name)) > 0),
    head_branch TEXT NOT NULL CHECK (length(trim(head_branch)) > 0),
    base_branch TEXT NOT NULL CHECK (length(trim(base_branch)) > 0),
    base_worktree_id TEXT,
    intended_commit TEXT,
    pushed_commit TEXT,
    display_id TEXT CHECK (display_id IS NULL OR length(display_id) <= 64),
    forge_kind TEXT CHECK (forge_kind IS NULL OR forge_kind IN ('GitHub', 'GitLab')),
    web_url TEXT CHECK (web_url IS NULL OR length(web_url) <= 2048),
    title TEXT CHECK (title IS NULL OR length(title) <= 256),
    status_summary TEXT CHECK (status_summary IS NULL OR length(status_summary) <= 300),
    is_draft INTEGER NOT NULL DEFAULT 1 CHECK (is_draft IN (0, 1)),
    stack_number INTEGER CHECK (stack_number IS NULL OR stack_number > 0),
    handled_keys TEXT NOT NULL DEFAULT '[]',
    fix_attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (fix_attempt_count >= 0),
    restack_onto_branch TEXT,
    restack_onto_commit TEXT,
    last_refreshed_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (session_id, worktree_id, generation)
);

-- What a session's user decided about publishing its node worktrees: the
-- remote and the normalized URL of the repository it resolved to, as the
-- confirmation named them, and whether they allowed it. Consent covers only
-- that remote and repository. Rows disappear with their session.
CREATE TABLE session_node_publish (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    remote_name TEXT NOT NULL CHECK (length(trim(remote_name)) > 0),
    repository_url TEXT NOT NULL CHECK (length(trim(repository_url)) > 0),
    is_enabled INTEGER NOT NULL CHECK (is_enabled IN (0, 1)),
    decided_at INTEGER NOT NULL
);
