-- A graph node now reserves its task worktree inside its durable claim, before
-- the host knows the commit the worktree starts from. Rows record the graph
-- node that owns the worktree and the branch it starts from; the commit is
-- fixed once, when the host creates the worktree, and a ready worktree always
-- has one. The size column stays empty until the host measures the worktree.
-- Rows written before this migration keep their commit and have no owner.
CREATE TABLE task_worktree_new (
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    id TEXT NOT NULL CHECK (length(trim(id)) > 0),
    graph_id TEXT CHECK (graph_id IS NULL OR length(trim(graph_id)) > 0),
    node_id TEXT CHECK (node_id IS NULL OR length(trim(node_id)) > 0),
    base_ref TEXT CHECK (base_ref IS NULL OR length(trim(base_ref)) > 0),
    base_commit TEXT CHECK (base_commit IS NULL OR length(trim(base_commit)) > 0),
    size_bytes INTEGER CHECK (size_bytes IS NULL OR size_bytes >= 0),
    state TEXT NOT NULL CHECK (state IN ('creating', 'ready', 'removing')),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    CHECK ((graph_id IS NULL) = (node_id IS NULL)),
    CHECK (state != 'ready' OR base_commit IS NOT NULL),
    PRIMARY KEY (session_id, id)
);
INSERT INTO task_worktree_new (session_id, id, base_commit, state, created_at, updated_at)
SELECT session_id, id, base_commit, state, created_at, updated_at
FROM task_worktree;
DROP TABLE task_worktree;
ALTER TABLE task_worktree_new RENAME TO task_worktree;
