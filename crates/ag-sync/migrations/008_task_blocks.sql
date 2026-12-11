-- A task's block, as "Tasks" in `docs/sync.md` describes: the reason an
-- open task cannot move until something outside Sync happens, and when it
-- was first blocked. The two are stored together or not at all, and only
-- on an open task: closing a task clears them in the same statement.
--
-- `tasks_blocked` finds a project's blocked tasks, the longest blocked
-- first, without reading its other tasks; a query that should use it
-- spells `status = 'open' AND blocked_at_ms IS NOT NULL` as literals.
--
-- The migration adds columns without a default, their checks, and an
-- index. It deletes no row. An image older than this migration refuses to
-- start against a database that ran it.

ALTER TABLE tasks
    ADD COLUMN blocked_reason TEXT,
    ADD COLUMN blocked_at_ms BIGINT,
    ADD CONSTRAINT tasks_blocked_at CHECK (blocked_at_ms >= 0),
    ADD CONSTRAINT tasks_blocked_both CHECK ((blocked_reason IS NULL) = (blocked_at_ms IS NULL)),
    ADD CONSTRAINT tasks_blocked_open CHECK (status = 'open' OR blocked_reason IS NULL);

CREATE INDEX tasks_blocked ON tasks (project_id, blocked_at_ms, number)
    WHERE status = 'open' AND blocked_at_ms IS NOT NULL;
