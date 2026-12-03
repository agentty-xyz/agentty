-- A restack moves a ready task worktree's branch onto a new base. Before the
-- host rebases, it records the branch head and the base as they were and
-- sets the new base in one write, so a crash at any point leaves enough to
-- finish the restack or put the old base back. All three columns are set
-- together, only while a restack is in progress, and only on a record with
-- a base branch and commit to move. Rows written before this migration have
-- no restack in progress.
ALTER TABLE task_worktree
ADD COLUMN restack_from_commit TEXT
    CHECK (restack_from_commit IS NULL OR length(trim(restack_from_commit)) > 0);
ALTER TABLE task_worktree
ADD COLUMN restack_from_base_ref TEXT
    CHECK (restack_from_base_ref IS NULL OR length(trim(restack_from_base_ref)) > 0);
ALTER TABLE task_worktree
ADD COLUMN restack_from_base_commit TEXT
    CHECK (restack_from_base_commit IS NULL OR length(trim(restack_from_base_commit)) > 0)
    CHECK ((restack_from_commit IS NULL) = (restack_from_base_ref IS NULL)
           AND (restack_from_commit IS NULL) = (restack_from_base_commit IS NULL))
    CHECK (restack_from_commit IS NULL OR (base_ref IS NOT NULL AND base_commit IS NOT NULL));
