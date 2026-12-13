-- The notice that tells a project's owner that Sync closed a milestone, and
-- how its delivery went: one per close. A milestone that is reopened and
-- closes again is a new close. The migration only adds: no other row
-- changes.

CREATE TABLE closure_notices (
    project_id BIGINT NOT NULL,
    milestone_number BIGINT NOT NULL,
    closed_at_ms BIGINT NOT NULL,
    status TEXT COLLATE "C" NOT NULL,
    outcome TEXT COLLATE "C",
    attempts BIGINT NOT NULL,
    due_at_ms BIGINT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    CONSTRAINT closure_notices_pkey PRIMARY KEY (project_id, milestone_number, closed_at_ms),
    CONSTRAINT closure_notices_milestone FOREIGN KEY (project_id, milestone_number) REFERENCES milestones (project_id, number),
    CONSTRAINT closure_notices_attempts CHECK (attempts >= 0),
    CONSTRAINT closure_notices_outcome CHECK (COALESCE(
CASE status
    WHEN 'sent' THEN (outcome = 'sent')
    WHEN 'skipped' THEN (outcome = ANY (ARRAY['no_address', 'opted_out', 'not_eligible', 'unconfigured']))
    ELSE (outcome IS NULL)
END, false)),
    CONSTRAINT closure_notices_status CHECK (status = ANY (ARRAY['pending', 'sent', 'skipped', 'obsolete', 'failed'])),
    CONSTRAINT closure_notices_times CHECK (closed_at_ms >= 0 AND due_at_ms >= 0 AND created_at_ms >= 0 AND updated_at_ms >= created_at_ms)
);

CREATE INDEX closure_notices_due ON closure_notices (due_at_ms) WHERE status = 'pending';
