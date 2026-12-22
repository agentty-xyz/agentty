-- The time a holder marks its live claim held on purpose until, and the notice
-- that tells the member a block waits on that its date came, with how the
-- delivery went: one per task and date. What a block waits on and when to look
-- at it again join the JSON a task's `blocked` column already holds, where a
-- block without them reads as a wait on something outside. The migration only
-- adds: no other row changes.

ALTER TABLE claim ADD COLUMN held_until_ms INTEGER;

CREATE TABLE wait_notice (
    project TEXT NOT NULL,
    task INTEGER NOT NULL,
    check_at_ms INTEGER NOT NULL,
    recipient INTEGER NOT NULL,
    attempts INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    due_at_ms INTEGER NOT NULL,
    outcome TEXT,
    status TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project, task, check_at_ms)
) STRICT;
