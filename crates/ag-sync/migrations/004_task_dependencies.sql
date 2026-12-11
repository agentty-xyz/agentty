-- A task's dependencies, as "Tasks" in `docs/sync.md` describes: the tasks of
-- its project that must be done before it can land.
--
-- A dependency names both tasks by number inside one project, and both
-- foreign keys hold the project, so no row can name another project's task.
-- `task_dependents` reads them by the task depended on.
--
-- `tasks_open` and `tasks_closed_by_milestone` let reads that need only a
-- project's open tasks, or the counts of its closed ones, skip its history.
-- A query that should use `tasks_open` spells `status = 'open'` as a
-- literal, so the planner can choose the partial index.
--
-- The events' check is rewritten once for every kind the planned task
-- changes record: the two of dependencies, which Sync records from now on,
-- and those of a task's block, its links, and its kind, so that their
-- changes alter only their own tables and can land in any order.
--
-- The migration only adds. Building the indexes and rewriting the check lock
-- their tables inside the migration's transaction, briefly at Sync's sizes.
-- An image older than this migration refuses to start against a database
-- that ran it.

CREATE TABLE task_dependencies (
    project_id BIGINT NOT NULL,
    task_number BIGINT NOT NULL,
    depends_on BIGINT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    CONSTRAINT task_dependencies_pkey PRIMARY KEY (project_id, task_number, depends_on),
    CONSTRAINT task_dependencies_task FOREIGN KEY (project_id, task_number)
        REFERENCES tasks (project_id, number),
    CONSTRAINT task_dependencies_target FOREIGN KEY (project_id, depends_on)
        REFERENCES tasks (project_id, number),
    CONSTRAINT task_dependencies_created CHECK (created_at_ms >= 0),
    CONSTRAINT task_dependencies_not_itself CHECK (task_number <> depends_on)
);

CREATE INDEX task_dependents ON task_dependencies (project_id, depends_on, task_number);

CREATE INDEX tasks_open ON tasks (project_id, number) WHERE status = 'open';

CREATE INDEX tasks_closed_by_milestone ON tasks (project_id, milestone_id, status)
    WHERE status <> 'open';

ALTER TABLE events
    DROP CONSTRAINT events_kind_check,
    ADD CONSTRAINT events_kind_check CHECK (
        kind IN (
            'task_created',
            'task_claimed',
            'claim_taken_over',
            'note_added',
            'claim_released',
            'task_finished',
            'task_canceled',
            'milestone_created',
            'milestone_edited',
            'milestone_done',
            'milestone_canceled',
            'milestone_reopened',
            'task_milestone_set',
            'task_milestone_cleared',
            'task_dependency_added',
            'task_dependency_removed',
            'task_blocked',
            'task_unblocked',
            'task_link_added',
            'task_link_removed',
            'task_kind_changed'
        )
    );
