-- A task may follow up a finished one, as "Tasks" in `docs/sync.md`
-- describes: a done or canceled task never reopens, so a new task that
-- continues its work names it. `follows_up` is that task's number in the
-- same project, which the foreign key keeps, and it is set only when the
-- task is created, so it always names an earlier task. Which tasks follow a
-- task up is read through the partial index.
--
-- The migration adds a column and its constraints only: every existing task
-- follows up nothing. It runs in one transaction and deletes no row.

ALTER TABLE tasks
    ADD COLUMN follows_up BIGINT,
    ADD CONSTRAINT tasks_follows_up_task FOREIGN KEY (project_id, follows_up)
        REFERENCES tasks (project_id, number),
    ADD CONSTRAINT tasks_follows_up_earlier CHECK (follows_up < number);

CREATE INDEX tasks_follow_ups ON tasks (project_id, follows_up, number)
    WHERE follows_up IS NOT NULL;
