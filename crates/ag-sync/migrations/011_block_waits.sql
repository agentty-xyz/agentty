-- What a block waits on and when to look at it again, the time a holder marks
-- its claim held on purpose until, and the notice that tells the member a
-- block waits on that its date came, with how the delivery went: one per task
-- and date. A block that waits on a member keeps the account and the login it
-- had when the block was set. Every block already there keeps null in the new
-- columns, which reads as a wait on something outside. Each constraint on a
-- table that exists is added unvalidated and then validated, which checks the
-- rows already there. The migration only adds: no existing row changes, and
-- no event kind joins the check.

ALTER TABLE tasks ADD COLUMN blocked_waits_on TEXT COLLATE "C";
ALTER TABLE tasks ADD COLUMN blocked_waits_on_github_id BIGINT;
ALTER TABLE tasks ADD COLUMN blocked_waits_on_github_login TEXT;
ALTER TABLE tasks ADD COLUMN blocked_check_at_ms BIGINT;

ALTER TABLE tasks ADD CONSTRAINT tasks_blocked_waits_on CHECK (blocked_waits_on = ANY (ARRAY['person', 'outside', 'date'])) NOT VALID;
ALTER TABLE tasks VALIDATE CONSTRAINT tasks_blocked_waits_on;

ALTER TABLE tasks ADD CONSTRAINT tasks_blocked_wait_blocked CHECK (
    blocked_reason IS NOT NULL
    OR (
        blocked_waits_on IS NULL
        AND blocked_waits_on_github_id IS NULL
        AND blocked_waits_on_github_login IS NULL
        AND blocked_check_at_ms IS NULL
    )
) NOT VALID;
ALTER TABLE tasks VALIDATE CONSTRAINT tasks_blocked_wait_blocked;

ALTER TABLE tasks ADD CONSTRAINT tasks_blocked_wait_person CHECK (
    (blocked_waits_on IS NOT DISTINCT FROM 'person') = (blocked_waits_on_github_id IS NOT NULL)
    AND (blocked_waits_on_github_id IS NULL) = (blocked_waits_on_github_login IS NULL)
    AND (blocked_waits_on_github_id IS NULL OR blocked_waits_on_github_id >= 0)
) NOT VALID;
ALTER TABLE tasks VALIDATE CONSTRAINT tasks_blocked_wait_person;

ALTER TABLE tasks ADD CONSTRAINT tasks_blocked_check_at CHECK (
    CASE
        WHEN blocked_check_at_ms IS NULL THEN COALESCE(blocked_waits_on, 'outside') = 'outside'
        ELSE blocked_check_at_ms >= 0
    END
) NOT VALID;
ALTER TABLE tasks VALIDATE CONSTRAINT tasks_blocked_check_at;

ALTER TABLE claims ADD COLUMN held_until_ms BIGINT;

ALTER TABLE claims ADD CONSTRAINT claims_held_until CHECK (held_until_ms >= 0) NOT VALID;
ALTER TABLE claims VALIDATE CONSTRAINT claims_held_until;

CREATE TABLE wait_notices (
    project_id BIGINT NOT NULL,
    task_number BIGINT NOT NULL,
    check_at_ms BIGINT NOT NULL,
    recipient_github_id BIGINT NOT NULL,
    status TEXT COLLATE "C" NOT NULL,
    outcome TEXT COLLATE "C",
    attempts BIGINT NOT NULL,
    due_at_ms BIGINT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    CONSTRAINT wait_notices_pkey PRIMARY KEY (project_id, task_number, check_at_ms),
    CONSTRAINT wait_notices_task FOREIGN KEY (project_id, task_number) REFERENCES tasks (project_id, number),
    CONSTRAINT wait_notices_recipient CHECK (recipient_github_id >= 0),
    CONSTRAINT wait_notices_attempts CHECK (attempts >= 0),
    CONSTRAINT wait_notices_outcome CHECK (COALESCE(
CASE status
    WHEN 'sent' THEN (outcome = 'sent')
    WHEN 'skipped' THEN (outcome = ANY (ARRAY['no_address', 'opted_out', 'not_eligible', 'unconfigured']))
    ELSE (outcome IS NULL)
END, false)),
    CONSTRAINT wait_notices_status CHECK (status = ANY (ARRAY['pending', 'sent', 'skipped', 'obsolete', 'failed'])),
    CONSTRAINT wait_notices_times CHECK (check_at_ms >= 0 AND due_at_ms >= 0 AND created_at_ms >= 0 AND updated_at_ms >= created_at_ms)
);

-- Serves the read of the notices that are due.
CREATE INDEX wait_notices_due ON wait_notices (due_at_ms) WHERE status = 'pending';

-- Serves the count of the notices an account was sent lately, in any project.
CREATE INDEX wait_notices_sent ON wait_notices (recipient_github_id, updated_at_ms) WHERE status = 'sent';
