-- The notice that tells the account that holds a claim that the claim went
-- stale, and the reminder that follows it, with how each delivery went: one of
-- each per task and quiet of its claim. The migration only adds: no other row
-- changes.

CREATE TABLE stale_claim_notice (
    project TEXT NOT NULL,
    task INTEGER NOT NULL,
    quiet_since_ms INTEGER NOT NULL,
    reminder INTEGER NOT NULL,
    attempts INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    due_at_ms INTEGER NOT NULL,
    outcome TEXT,
    status TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project, task, quiet_since_ms, reminder)
) STRICT;
