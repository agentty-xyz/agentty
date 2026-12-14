-- The workers an account reports: one machine's latest report per account and
-- name, whatever the letter case of the name, which `name_key` holds in lower
-- case. The migration only adds: no other row changes.

CREATE TABLE worker (
    github_id INTEGER NOT NULL,
    name_key TEXT NOT NULL,
    free_disk_gb INTEGER NOT NULL,
    max_slots INTEGER NOT NULL,
    memory_pressure TEXT NOT NULL,
    name TEXT NOT NULL,
    pool TEXT NOT NULL,
    repositories TEXT NOT NULL,
    reported_at_ms INTEGER NOT NULL,
    PRIMARY KEY (github_id, name_key),
    CHECK (max_slots BETWEEN 1 AND 32),
    CHECK (memory_pressure IN ('normal', 'warn', 'critical')),
    CHECK (name_key = lower(name))
) STRICT;
