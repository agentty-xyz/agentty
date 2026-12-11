-- A task's kind gains `checkpoint`, as "Tasks" in `docs/sync.md` describes:
-- work not planned yet, whose produced tasks follow it up. A checkpoint,
-- like ordinary work, names no `found_in`, which `tasks_found_in_bug`
-- already keeps to bugs.
--
-- The migration rewrites one check to admit one more value. It changes
-- and deletes no row. An image older than this migration refuses to start
-- against a database that ran it.

ALTER TABLE tasks
    DROP CONSTRAINT tasks_kind,
    ADD CONSTRAINT tasks_kind CHECK (kind IN ('task', 'bug', 'checkpoint'));
