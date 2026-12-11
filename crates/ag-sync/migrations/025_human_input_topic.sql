-- A forecast's topic, the subject of its question, as "Tasks" and "Storage" in
-- `docs/sync.md` describe: one of a fixed set, optional, and only on a forecast
-- above `none`.
--
-- The migration only adds, to `tasks`, one nullable column with no default and
-- one named check that reads every row once. Every stored forecast stays
-- without a topic: no row is rewritten and no existing value changes. It waits
-- at most five seconds for the table's lock, so a long transaction fails the
-- start, which the platform retries, instead of stalling every write behind
-- it. An image older than this migration names the columns it reads and
-- writes, so it keeps working against the new one; it ignores the topic.

SET LOCAL lock_timeout = '5s';

ALTER TABLE tasks
    ADD COLUMN human_input_topic TEXT,
    ADD CONSTRAINT tasks_human_input_topic CHECK (
        human_input_topic IS NULL OR (
            COALESCE(human_input_level IN ('likely', 'certain', 'required'), false)
            AND human_input_topic IN (
                'merge',
                'takeover',
                'dependency_bump',
                'data_deletion',
                'spending',
                'release',
                'public_api_break'
            )
        )
    );
