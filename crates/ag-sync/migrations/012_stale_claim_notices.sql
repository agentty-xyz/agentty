-- The notice that tells the account that holds a claim that the claim went
-- stale, and the reminder that follows it if the claim is still held and
-- still stale, with how each delivery went: one of each per task and quiet of
-- its claim, which starts at the claim's last activity or the date it was held
-- until. A claim that goes stale again after either is a new key. The
-- migration only adds: no other row changes.

CREATE TABLE stale_claim_notices (
    project_id BIGINT NOT NULL,
    task_number BIGINT NOT NULL,
    quiet_since_ms BIGINT NOT NULL,
    reminder BOOLEAN NOT NULL,
    status TEXT COLLATE "C" NOT NULL,
    outcome TEXT COLLATE "C",
    attempts BIGINT NOT NULL,
    due_at_ms BIGINT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    CONSTRAINT stale_claim_notices_pkey PRIMARY KEY (project_id, task_number, quiet_since_ms, reminder),
    CONSTRAINT stale_claim_notices_task FOREIGN KEY (project_id, task_number) REFERENCES tasks (project_id, number),
    CONSTRAINT stale_claim_notices_attempts CHECK (attempts >= 0),
    CONSTRAINT stale_claim_notices_outcome CHECK (COALESCE(
CASE status
    WHEN 'sent' THEN (outcome = 'sent')
    WHEN 'skipped' THEN (outcome = ANY (ARRAY['no_address', 'opted_out', 'not_eligible', 'unconfigured']))
    ELSE (outcome IS NULL)
END, false)),
    CONSTRAINT stale_claim_notices_status CHECK (status = ANY (ARRAY['pending', 'sent', 'skipped', 'obsolete', 'failed'])),
    CONSTRAINT stale_claim_notices_times CHECK (quiet_since_ms >= 0 AND due_at_ms >= 0 AND created_at_ms >= 0 AND updated_at_ms >= created_at_ms)
);

CREATE INDEX stale_claim_notices_due ON stale_claim_notices (due_at_ms) WHERE status = 'pending';
