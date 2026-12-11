-- A task's kind, as "Tasks" in `docs/sync.md` describes: ordinary work, or
-- a bug, the fix of a defect found in merged code, in CI, or by a user. A
-- bug may name where it was found, as one link: a target with an optional
-- label. Only a bug names one, and a label needs its target.
--
-- Every existing task is ordinary work. `tasks_open_bugs` counts a
-- project's open bugs without reading its other tasks; a query that should
-- use it spells `status = 'open' AND kind = 'bug'` as literals.
--
-- The migration adds columns, with a constant default, their checks, and an
-- index. It deletes no row. An image older than this migration refuses to
-- start against a database that ran it.

ALTER TABLE tasks
    ADD COLUMN kind TEXT NOT NULL DEFAULT 'task',
    ADD COLUMN found_in_target TEXT,
    ADD COLUMN found_in_label TEXT,
    ADD CONSTRAINT tasks_kind CHECK (kind IN ('task', 'bug')),
    ADD CONSTRAINT tasks_found_in_bug CHECK (found_in_target IS NULL OR kind = 'bug'),
    ADD CONSTRAINT tasks_found_in_label CHECK (
        found_in_label IS NULL OR found_in_target IS NOT NULL
    );

CREATE INDEX tasks_open_bugs ON tasks (project_id) WHERE status = 'open' AND kind = 'bug';
