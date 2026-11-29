-- The host measures each ready task worktree in the background and stops a
-- walk that would take too long, such as one through a large build directory;
-- the size it records is then only a lower bound.
ALTER TABLE task_worktree
ADD COLUMN is_size_lower_bound INTEGER NOT NULL DEFAULT 0
CHECK (is_size_lower_bound IN (0, 1));
