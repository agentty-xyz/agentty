-- Every task names its milestone, as "Tasks" in `docs/sync.md` describes.
--
-- First, every project whose key is not `agentty` is deleted with every row
-- that belongs to it: the owner removed all other projects, which Agentty
-- had created for other repositories with open tasks nobody would file,
-- before milestones became required. No foreign key cascades, so the rows
-- go before what they reference: links, dependencies, claims, and events,
-- then tasks, milestones, and the projects. Every reference stays inside
-- one project, so no row of an `agentty` project is touched, and tokens
-- belong to accounts, not projects, so they stay.
--
-- An open task without a milestone is work someone still has to file, so
-- the migration refuses to run while any is left, naming how many there
-- are and their projects' keys; file them through Sync's MCP tools first.
--
-- Each project with closed tasks under no milestone gets one done milestone,
-- "Before milestones were required", numbered next in the project, which
-- takes them all. It is created by the creator of the lowest-numbered of
-- them, when the earliest of them was created, and closed and last changed
-- when the latest of them closed. No other task is deleted and no event is
-- appended. Then a task's milestone becomes required.
--
-- The migration runs in one transaction, so a refusal changes nothing, not
-- even the deletion. An image older than this migration refuses to start
-- against a database that ran it.

CREATE TEMPORARY TABLE removed_projects ON COMMIT DROP AS
SELECT projects.id FROM projects WHERE projects.key <> 'agentty';

DELETE FROM task_links WHERE project_id IN (SELECT id FROM removed_projects);
DELETE FROM task_dependencies WHERE project_id IN (SELECT id FROM removed_projects);
DELETE FROM claims WHERE project_id IN (SELECT id FROM removed_projects);
DELETE FROM events WHERE project_id IN (SELECT id FROM removed_projects);
DELETE FROM tasks WHERE project_id IN (SELECT id FROM removed_projects);
DELETE FROM milestones WHERE project_id IN (SELECT id FROM removed_projects);
DELETE FROM projects WHERE id IN (SELECT id FROM removed_projects);

DO $$
DECLARE
    unfiled BIGINT;
    keys TEXT;
BEGIN
    SELECT count(*), string_agg(DISTINCT projects.key, ', ' ORDER BY projects.key)
    INTO unfiled, keys
    FROM tasks
    JOIN projects ON projects.id = tasks.project_id
    WHERE tasks.status = 'open' AND tasks.milestone_id IS NULL;

    IF unfiled > 0 THEN
        RAISE EXCEPTION
            '% open tasks have no milestone, in projects %; file each under an open milestone through Sync''s MCP tools, then start Sync again',
            unfiled, keys;
    END IF;
END
$$;

CREATE TEMPORARY TABLE unfiled_projects ON COMMIT DROP AS
SELECT
    tasks.project_id,
    min(tasks.created_at_ms) AS created_at_ms,
    max(tasks.closed_at_ms) AS closed_at_ms,
    (array_agg(tasks.created_by ORDER BY tasks.number))[1] AS created_by
FROM tasks
WHERE tasks.milestone_id IS NULL
GROUP BY tasks.project_id;

INSERT INTO milestones (
    project_id, number, title, goal, status, created_by, created_at_ms, updated_at_ms,
    closed_at_ms
)
SELECT
    unfiled.project_id, projects.next_milestone_number, 'Before milestones were required',
    'The tasks that closed while a task could be filed under no milestone.', 'done',
    unfiled.created_by, unfiled.created_at_ms, unfiled.closed_at_ms, unfiled.closed_at_ms
FROM unfiled_projects unfiled
JOIN projects ON projects.id = unfiled.project_id;

UPDATE tasks
SET milestone_id = milestones.id
FROM unfiled_projects unfiled
JOIN projects ON projects.id = unfiled.project_id
JOIN milestones
    ON milestones.project_id = unfiled.project_id
    AND milestones.number = projects.next_milestone_number
WHERE tasks.project_id = unfiled.project_id AND tasks.milestone_id IS NULL;

UPDATE projects
SET next_milestone_number = next_milestone_number + 1
FROM unfiled_projects unfiled
WHERE projects.id = unfiled.project_id;

ALTER TABLE tasks ALTER COLUMN milestone_id SET NOT NULL;

-- Every task has a milestone now, so the index of tasks by milestone needs
-- no condition.
DROP INDEX tasks_by_milestone;
CREATE INDEX tasks_by_milestone ON tasks (milestone_id, number);
