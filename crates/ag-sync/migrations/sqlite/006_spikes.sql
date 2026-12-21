-- The experiment of a spike, a task that tests a hypothesis within a time box,
-- as JSON, and what a finished spike found out. A task that is no spike keeps
-- null in both. The migration only adds: no other row changes.

ALTER TABLE task ADD COLUMN spike TEXT;
ALTER TABLE task ADD COLUMN spike_outcome TEXT;
