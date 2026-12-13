-- The notice that tells a project's owner that Sync closed a milestone, and
-- how its delivery went: one per close. The migration only adds: no other row
-- changes.

CREATE TABLE closure_notice (
    project TEXT NOT NULL,
    milestone INTEGER NOT NULL,
    closed_at_ms INTEGER NOT NULL,
    attempts INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    due_at_ms INTEGER NOT NULL,
    outcome TEXT,
    status TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project, milestone, closed_at_ms)
) STRICT;
