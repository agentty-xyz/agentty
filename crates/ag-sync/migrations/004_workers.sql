-- The workers an account reports: one machine's latest report per account and
-- name, whatever the letter case of the name. A worker belongs to an account,
-- not to a project, so the table names no project. `disk_floor_gb` is null when
-- the report leaves the floor to Sync's default. The migration only adds: no
-- other row changes.

CREATE TABLE workers (
    github_id BIGINT NOT NULL,
    name_key TEXT COLLATE "C" GENERATED ALWAYS AS (lower(name)) STORED,
    name TEXT COLLATE "C" NOT NULL,
    pool TEXT COLLATE "C" NOT NULL,
    cores INTEGER NOT NULL,
    load_1m DOUBLE PRECISION NOT NULL,
    load_5m DOUBLE PRECISION NOT NULL,
    load_15m DOUBLE PRECISION NOT NULL,
    memory_pressure TEXT COLLATE "C" NOT NULL,
    disk_free_gb BIGINT NOT NULL,
    disk_total_gb BIGINT NOT NULL,
    disk_floor_gb BIGINT,
    max_slots INTEGER NOT NULL,
    repositories TEXT[] DEFAULT '{}'::TEXT[] NOT NULL,
    reported_at_ms BIGINT NOT NULL,
    CONSTRAINT workers_pkey PRIMARY KEY (github_id, name_key),
    CONSTRAINT workers_github_id CHECK (github_id >= 0),
    CONSTRAINT workers_name CHECK (name ~ '^[A-Za-z0-9._-]{1,64}$'),
    CONSTRAINT workers_pool CHECK (pool ~ '^[A-Za-z0-9._-]{1,64}$'),
    CONSTRAINT workers_cores CHECK (cores BETWEEN 1 AND 4096),
    CONSTRAINT workers_load CHECK (
        load_1m BETWEEN 0 AND 100000
        AND load_5m BETWEEN 0 AND 100000
        AND load_15m BETWEEN 0 AND 100000
    ),
    CONSTRAINT workers_memory_pressure CHECK (memory_pressure = ANY (ARRAY['normal', 'warn', 'critical'])),
    CONSTRAINT workers_disk CHECK (
        disk_total_gb BETWEEN 0 AND 1000000
        AND disk_free_gb BETWEEN 0 AND disk_total_gb
        AND (disk_floor_gb IS NULL OR disk_floor_gb BETWEEN 0 AND 1000000)
    ),
    CONSTRAINT workers_max_slots CHECK (max_slots BETWEEN 1 AND 32),
    CONSTRAINT workers_repositories CHECK (cardinality(repositories) <= 20),
    CONSTRAINT workers_reported_at_ms CHECK (reported_at_ms >= 0)
);
