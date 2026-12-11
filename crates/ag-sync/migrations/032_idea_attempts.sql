-- How many times a planner run took an idea, and the index of the read that
-- recovers the ideas a stopped run left `planning`, as "Ideas" and "Storage"
-- in `docs/sync.md` describe: the column `attempts`, which `take_idea` adds
-- one to in the step that moves an idea to `planning`, its check, and the
-- partial index `ideas_running`, which spells `state = 'planning'` as a
-- literal, over the time the idea moved.
--
-- The migration only adds the column, zero for every row, its check, and the
-- index; no existing value changes. It waits at most five seconds for the
-- table's lock, so a long transaction fails the start, which the platform
-- retries, instead of stalling every write behind it. An image older than
-- this migration keeps working against the new column, which it ignores,
-- though it never recovers an idea.

SET LOCAL lock_timeout = '5s';

ALTER TABLE ideas
    ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0,
    ADD CONSTRAINT ideas_attempts CHECK (attempts >= 0);

CREATE INDEX ideas_running ON ideas (updated_at_ms) WHERE state = 'planning';
