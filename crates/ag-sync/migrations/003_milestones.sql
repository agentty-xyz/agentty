-- Milestones replace task parents, as "Milestones" in `docs/sync.md`
-- describes: a project's tasks serve its milestones, two levels in all.
--
-- A milestone has an identifier of its own and keeps its project beside it,
-- as a project keeps its owner, so milestones can later span an account's
-- projects without renumbering what names them. Tasks and events name a
-- milestone by that identifier together with their own project, and the
-- foreign keys hold both, so no row can name another project's milestone.
--
-- Every task that had children and no parent becomes a milestone: its
-- title, its brief as the goal, its creator, and its times, numbered in the
-- order of the tasks' numbers within the project. That task and every task
-- below it, at any depth, are filed under the new milestone, so a task with
-- children below the top of its tree becomes a plain task of its top task's
-- milestone. The milestone is open while any task of its tree is open, and
-- otherwise takes the top task's status and closing time. Every task,
-- claim, and event is kept, no event is appended, and then the parent
-- column goes.
--
-- The migration runs in one transaction and deletes no row. An image older
-- than this migration refuses to start against a database that ran it.

ALTER TABLE projects
    ADD COLUMN next_milestone_number BIGINT NOT NULL DEFAULT 1
        CHECK (next_milestone_number >= 1);

-- A closed milestone keeps when it closed; an open one has not.
CREATE TABLE milestones (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    project_id BIGINT NOT NULL REFERENCES projects (id),
    number BIGINT NOT NULL CHECK (number >= 1),
    title TEXT NOT NULL,
    goal TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('open', 'done', 'canceled')),
    created_by TEXT NOT NULL,
    created_at_ms BIGINT NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms BIGINT NOT NULL CHECK (updated_at_ms >= 0),
    closed_at_ms BIGINT CHECK (closed_at_ms >= 0),
    CONSTRAINT milestones_project_number UNIQUE (project_id, number),
    CONSTRAINT milestones_project_id UNIQUE (project_id, id),
    CHECK ((status = 'open') = (closed_at_ms IS NULL))
);

ALTER TABLE tasks
    ADD COLUMN milestone_id BIGINT,
    ADD CONSTRAINT tasks_milestone_in_project FOREIGN KEY (project_id, milestone_id)
        REFERENCES milestones (project_id, id);

CREATE INDEX tasks_by_milestone ON tasks (milestone_id, number) WHERE milestone_id IS NOT NULL;

-- An event names a task, a milestone, or both.
ALTER TABLE events
    ALTER COLUMN task_number DROP NOT NULL,
    ADD COLUMN milestone_id BIGINT,
    ADD CONSTRAINT events_milestone_in_project FOREIGN KEY (project_id, milestone_id)
        REFERENCES milestones (project_id, id),
    ADD CONSTRAINT events_names_something CHECK (
        task_number IS NOT NULL OR milestone_id IS NOT NULL
    ),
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
            'task_milestone_cleared'
        )
    );

CREATE INDEX events_by_milestone ON events (milestone_id, seq) WHERE milestone_id IS NOT NULL;

-- The tasks that become milestones, each with its milestone's number.
CREATE TEMPORARY TABLE milestone_roots ON COMMIT DROP AS
SELECT
    root.project_id,
    root.number AS task_number,
    row_number() OVER (PARTITION BY root.project_id ORDER BY root.number) AS milestone_number
FROM tasks root
WHERE root.parent IS NULL
    AND EXISTS (
        SELECT 1 FROM tasks child
        WHERE child.project_id = root.project_id AND child.parent = root.number
    );

-- Each root and everything below it, at any depth, with the root it is
-- under. The parents form trees, because a task names its parent when it
-- is created and the parent exists by then.
CREATE TEMPORARY TABLE milestone_tree ON COMMIT DROP AS
WITH RECURSIVE tree (project_id, root, number) AS (
    SELECT project_id, task_number, task_number FROM milestone_roots
    UNION ALL
    SELECT child.project_id, tree.root, child.number
    FROM tasks child
    JOIN tree ON child.project_id = tree.project_id AND child.parent = tree.number
)
SELECT project_id, root, number FROM tree;

INSERT INTO milestones (
    project_id, number, title, goal, status, created_by, created_at_ms, updated_at_ms,
    closed_at_ms
)
SELECT
    task.project_id, roots.milestone_number, task.title, task.brief,
    CASE WHEN still_open.any_open THEN 'open' ELSE task.status END,
    task.created_by, task.created_at_ms, task.updated_at_ms,
    CASE WHEN still_open.any_open THEN NULL ELSE task.closed_at_ms END
FROM milestone_roots roots
JOIN tasks task ON task.project_id = roots.project_id AND task.number = roots.task_number
CROSS JOIN LATERAL (
    SELECT EXISTS (
        SELECT 1 FROM milestone_tree tree
        JOIN tasks member ON member.project_id = tree.project_id AND member.number = tree.number
        WHERE tree.project_id = roots.project_id
            AND tree.root = roots.task_number
            AND member.status = 'open'
    ) AS any_open
) still_open;

UPDATE tasks
SET milestone_id = milestones.id
FROM milestone_tree tree
JOIN milestone_roots roots
    ON roots.project_id = tree.project_id AND roots.task_number = tree.root
JOIN milestones
    ON milestones.project_id = roots.project_id AND milestones.number = roots.milestone_number
WHERE tasks.project_id = tree.project_id AND tasks.number = tree.number;

UPDATE projects
SET next_milestone_number = 1 + coalesce(
    (SELECT max(roots.milestone_number) FROM milestone_roots roots
     WHERE roots.project_id = projects.id),
    0
);

-- Dropping the column also drops its foreign key and `tasks_by_parent`.
ALTER TABLE tasks DROP COLUMN parent;
