-- The workers an account reports: one machine's latest report per account and
-- name, whatever the letter case of the name. A worker belongs to an account,
-- not to a project, so the table names no project. The migration only adds: no
-- other row changes.

CREATE TABLE workers (
    github_id BIGINT NOT NULL,
    name_key TEXT COLLATE "C" GENERATED ALWAYS AS (lower(name)) STORED,
    name TEXT COLLATE "C" NOT NULL,
    pool TEXT COLLATE "C" NOT NULL,
    max_slots INTEGER NOT NULL,
    free_disk_gb BIGINT NOT NULL,
    memory_pressure TEXT COLLATE "C" NOT NULL,
    repositories TEXT[] DEFAULT '{}'::TEXT[] NOT NULL,
    reported_at_ms BIGINT NOT NULL,
    CONSTRAINT workers_pkey PRIMARY KEY (github_id, name_key),
    CONSTRAINT workers_github_id CHECK (github_id >= 0),
    CONSTRAINT workers_name CHECK (name ~ '^[A-Za-z0-9._-]{1,64}$'),
    CONSTRAINT workers_pool CHECK (pool ~ '^[A-Za-z0-9._-]{1,64}$'),
    CONSTRAINT workers_max_slots CHECK (max_slots BETWEEN 1 AND 32),
    CONSTRAINT workers_free_disk_gb CHECK (free_disk_gb >= 0),
    CONSTRAINT workers_memory_pressure CHECK (memory_pressure = ANY (ARRAY['normal', 'warn', 'critical'])),
    CONSTRAINT workers_repositories CHECK (cardinality(repositories) <= 20),
    CONSTRAINT workers_reported_at_ms CHECK (reported_at_ms >= 0)
);
