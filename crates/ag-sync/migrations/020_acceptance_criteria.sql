-- Acceptance criteria on tasks and milestones, as "Tasks" and "Milestones" in
-- `docs/sync.md` describe: an ordered list of at most ten short sentences
-- that says what must be true for the work to count as done, and whether the
-- session that closed it confirmed them.
--
-- The migration only adds, to `tasks` and to `milestones`, an empty list and
-- a false flag, each with a named check. A constant default is not written
-- into any row, so no row is rewritten, and each check reads every row once;
-- no existing value changes. A flag is true only on a done row. It waits at
-- most five seconds for each table's lock, so a long transaction fails the
-- start, which the platform retries, instead of stalling every write behind
-- it. An image older than this migration names the columns it reads and
-- writes, so it keeps working against the new ones.

SET LOCAL lock_timeout = '5s';

ALTER TABLE tasks
    ADD COLUMN acceptance_criteria TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN criteria_confirmed BOOLEAN NOT NULL DEFAULT false,
    ADD CONSTRAINT tasks_acceptance_criteria_max CHECK (cardinality(acceptance_criteria) <= 10),
    ADD CONSTRAINT tasks_criteria_confirmed_done CHECK (NOT criteria_confirmed OR status = 'done');

ALTER TABLE milestones
    ADD COLUMN acceptance_criteria TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN criteria_confirmed BOOLEAN NOT NULL DEFAULT false,
    ADD CONSTRAINT milestones_acceptance_criteria_max CHECK (
        cardinality(acceptance_criteria) <= 10
    ),
    ADD CONSTRAINT milestones_criteria_confirmed_done CHECK (
        NOT criteria_confirmed OR status = 'done'
    );
