-- The notices Sync sends a task's creator when their unanswered question is
-- about to stop the work, as "Question notices" and "Storage" in
-- `docs/sync.md` describe: one row per task and forecast `set_at_ms`, so a
-- question is emailed at most once however often its gate is read.
--
-- `status` is `pending`, `sent`, `skipped`, `obsolete`, or `failed`.
-- `outcome` is the platform's answer and is set for `sent` (`sent`) and
-- `skipped` (`no_address`, `opted_out`, `not_eligible`, or `unconfigured`)
-- only. `attempts` counts the calls made, `due_at_ms` is when a pending
-- notice is next due, and `updated_at_ms` is its last change, its ending once
-- it is not pending. The foreign key keeps every notice in its task's
-- project, and `question_notices_due` serves the read of due notices.
--
-- The migration only adds: an empty table and its index. No row changes, and
-- an image older than this migration refuses to start against a database
-- that ran it.

CREATE TABLE question_notices (
    project_id BIGINT NOT NULL,
    task_number BIGINT NOT NULL,
    set_at_ms BIGINT NOT NULL,
    status TEXT COLLATE "C" NOT NULL,
    outcome TEXT COLLATE "C",
    attempts BIGINT NOT NULL,
    due_at_ms BIGINT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    CONSTRAINT question_notices_pkey PRIMARY KEY (project_id, task_number, set_at_ms),
    CONSTRAINT question_notices_task FOREIGN KEY (project_id, task_number)
        REFERENCES tasks (project_id, number),
    CONSTRAINT question_notices_times CHECK (
        set_at_ms >= 0 AND due_at_ms >= 0 AND created_at_ms >= 0
        AND updated_at_ms >= created_at_ms
    ),
    CONSTRAINT question_notices_attempts CHECK (attempts >= 0),
    CONSTRAINT question_notices_status CHECK (
        status IN ('pending', 'sent', 'skipped', 'obsolete', 'failed')
    ),
    CONSTRAINT question_notices_outcome CHECK (
        COALESCE(
            CASE status
                WHEN 'sent' THEN outcome = 'sent'
                WHEN 'skipped' THEN
                    outcome IN ('no_address', 'opted_out', 'not_eligible', 'unconfigured')
                ELSE outcome IS NULL
            END,
            false
        )
    )
);

CREATE INDEX question_notices_due ON question_notices (due_at_ms) WHERE status = 'pending';
