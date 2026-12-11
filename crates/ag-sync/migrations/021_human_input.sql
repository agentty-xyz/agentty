-- A task's human-input forecast and the input a person recorded for it, as
-- "Tasks" and "Storage" in `docs/sync.md` describe: the level of input the
-- task will need, its kind, when it is needed, and what it is, set when the
-- task is filed, and the latest answer, its text, who gave it, and when.
--
-- The migration only adds, to `tasks`, eight nullable columns with no
-- default, three named checks, and the index of the owner queue, and admits
-- the two new event kinds. Every stored task stays unset, which is not
-- `none`: no row is rewritten and no existing value changes, and the checks
-- read every row once. It waits at most five seconds for each table's lock,
-- so a long transaction fails the start, which the platform retries,
-- instead of stalling every write behind it. An image older than this
-- migration names the columns it reads and writes, so it keeps working
-- against the new ones; it ignores the forecast and its gate, and refuses
-- to read an event of the new kinds, which is why the platform deploys
-- first.

SET LOCAL lock_timeout = '5s';

ALTER TABLE tasks
    ADD COLUMN human_input_level TEXT,
    ADD COLUMN human_input_kind TEXT,
    ADD COLUMN human_input_when TEXT,
    ADD COLUMN human_input_what TEXT,
    ADD COLUMN human_input_set_at_ms BIGINT,
    ADD COLUMN human_input_text TEXT,
    ADD COLUMN human_input_by TEXT,
    ADD COLUMN human_input_at_ms BIGINT,
    ADD CONSTRAINT tasks_human_input_shape CHECK (
        COALESCE(
            CASE
                WHEN human_input_level IS NULL THEN
                    human_input_kind IS NULL AND human_input_when IS NULL
                    AND human_input_what IS NULL AND human_input_set_at_ms IS NULL
                WHEN human_input_level = 'none' THEN
                    human_input_kind IS NULL AND human_input_when IS NULL
                    AND human_input_what IS NULL AND human_input_set_at_ms >= 0
                WHEN human_input_level IN ('likely', 'certain') THEN
                    human_input_kind IN ('decision', 'access', 'manual_action', 'approval')
                    AND human_input_when IN ('before_start', 'mid_work', 'at_landing')
                    AND char_length(human_input_what) BETWEEN 1 AND 200
                    AND human_input_set_at_ms >= 0
                WHEN human_input_level = 'required' THEN
                    human_input_kind IN ('decision', 'access', 'manual_action', 'approval')
                    AND human_input_when IN ('before_start', 'at_landing')
                    AND char_length(human_input_what) BETWEEN 1 AND 200
                    AND human_input_set_at_ms >= 0
                ELSE false
            END,
            false
        )
    ),
    ADD CONSTRAINT tasks_human_input_recorded CHECK (
        (human_input_text IS NULL) = (human_input_by IS NULL)
        AND (human_input_text IS NULL) = (human_input_at_ms IS NULL)
        AND (human_input_text IS NULL OR human_input_level IS NOT NULL)
        AND (human_input_text IS NULL OR (
            char_length(human_input_text) BETWEEN 1 AND 2000 AND human_input_at_ms >= 0
        ))
    );

-- The owner queue: the open tasks forecast to need input that nobody has
-- recorded. The predicate spells `status` as a literal so the planner can
-- match a query that does.
CREATE INDEX tasks_owner_queue ON tasks (project_id, number)
    WHERE status = 'open'
        AND human_input_level IN ('likely', 'certain', 'required')
        AND human_input_text IS NULL;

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
            'milestone_urgency_changed',
            'milestone_dependency_added',
            'milestone_dependency_removed',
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
            'task_kind_changed',
            'task_edited',
            'task_repository_set',
            'task_human_input_set',
            'human_input_recorded',
            'project_repository_added',
            'project_repository_removed'
        )
    );
