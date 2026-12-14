-- The workers an account reports: one machine's latest report per account and
-- name, whatever the letter case of the name, which `name_key` holds in lower
-- case. Each load average is kept as its JSON number, and `disk_floor_gb` is
-- null when the report leaves the floor to Sync's default. The migration only
-- adds: no other row changes.

CREATE TABLE worker (
    github_id INTEGER NOT NULL,
    name_key TEXT NOT NULL,
    cores INTEGER NOT NULL,
    disk_floor_gb INTEGER,
    disk_free_gb INTEGER NOT NULL,
    disk_total_gb INTEGER NOT NULL,
    load_1m TEXT NOT NULL,
    load_5m TEXT NOT NULL,
    load_15m TEXT NOT NULL,
    max_slots INTEGER NOT NULL,
    memory_pressure TEXT NOT NULL,
    name TEXT NOT NULL,
    pool TEXT NOT NULL,
    repositories TEXT NOT NULL,
    reported_at_ms INTEGER NOT NULL,
    PRIMARY KEY (github_id, name_key),
    CHECK (cores BETWEEN 1 AND 4096),
    CHECK (max_slots BETWEEN 1 AND 32),
    CHECK (memory_pressure IN ('normal', 'warn', 'critical')),
    CHECK (name_key = lower(name))
) STRICT;
