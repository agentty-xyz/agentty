-- Sync's schema, as `docs/sync.md` describes it. A migration that was applied
-- is never edited; a change is a new numbered file.
--
-- Times are milliseconds since the Unix epoch, as the `Store` port passes
-- them. Numbers the port passes as `u64` are `BIGINT`s that are never
-- negative. Keys and token identifiers sort bytewise, as the in-memory store
-- sorts them.

-- A project row carries the counters that number its tasks and events
-- without gaps, and every write to the project locks the row first: it is
-- the project's lock.
CREATE TABLE projects (
    key TEXT COLLATE "C" PRIMARY KEY,
    name TEXT NOT NULL,
    repository TEXT,
    created_at_ms BIGINT NOT NULL CHECK (created_at_ms >= 0),
    next_task_number BIGINT NOT NULL DEFAULT 1 CHECK (next_task_number >= 1),
    next_event_seq BIGINT NOT NULL DEFAULT 1 CHECK (next_event_seq >= 1)
);

-- A finished or canceled task keeps when it closed; an open task has not.
CREATE TABLE tasks (
    project_key TEXT COLLATE "C" NOT NULL REFERENCES projects (key),
    number BIGINT NOT NULL CHECK (number >= 1),
    parent BIGINT,
    title TEXT NOT NULL,
    brief TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('open', 'done', 'canceled')),
    summary TEXT,
    result_url TEXT,
    created_by TEXT NOT NULL,
    created_at_ms BIGINT NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms BIGINT NOT NULL CHECK (updated_at_ms >= 0),
    closed_at_ms BIGINT CHECK (closed_at_ms >= 0),
    PRIMARY KEY (project_key, number),
    FOREIGN KEY (project_key, parent) REFERENCES tasks (project_key, number),
    CHECK ((status = 'open') = (closed_at_ms IS NULL))
);

CREATE INDEX tasks_by_parent ON tasks (project_key, parent) WHERE parent IS NOT NULL;

CREATE INDEX tasks_closed_latest ON tasks (project_key, closed_at_ms DESC, number DESC)
    WHERE status <> 'open';

-- Every claim a task had. A claim is live until it ends; only the SHA-256
-- hash of its `claim_id` is kept.
CREATE TABLE claims (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    project_key TEXT COLLATE "C" NOT NULL,
    task_number BIGINT NOT NULL,
    id_hash BYTEA NOT NULL CHECK (octet_length(id_hash) = 32),
    github_id BIGINT NOT NULL CHECK (github_id >= 0),
    github_login TEXT NOT NULL,
    session TEXT,
    claimed_at_ms BIGINT NOT NULL CHECK (claimed_at_ms >= 0),
    last_activity_at_ms BIGINT NOT NULL CHECK (last_activity_at_ms >= 0),
    ended_at_ms BIGINT CHECK (ended_at_ms >= 0),
    FOREIGN KEY (project_key, task_number) REFERENCES tasks (project_key, number)
);

-- At most one live claim per task.
CREATE UNIQUE INDEX claims_one_live_per_task ON claims (project_key, task_number)
    WHERE ended_at_ms IS NULL;

-- The append-only log of every change; rows are never updated or deleted.
CREATE TABLE events (
    project_key TEXT COLLATE "C" NOT NULL REFERENCES projects (key),
    seq BIGINT NOT NULL CHECK (seq >= 1),
    task_number BIGINT NOT NULL,
    kind TEXT NOT NULL CHECK (
        kind IN (
            'task_created',
            'task_claimed',
            'claim_taken_over',
            'note_added',
            'claim_released',
            'task_finished',
            'task_canceled'
        )
    ),
    actor TEXT NOT NULL,
    session TEXT,
    body TEXT,
    at_ms BIGINT NOT NULL CHECK (at_ms >= 0),
    PRIMARY KEY (project_key, seq),
    FOREIGN KEY (project_key, task_number) REFERENCES tasks (project_key, number)
);

CREATE INDEX events_by_task ON events (project_key, task_number, seq);

-- Live tokens by the SHA-256 hash of their secret. Revoking one deletes it.
CREATE TABLE tokens (
    hash BYTEA PRIMARY KEY CHECK (octet_length(hash) = 32),
    id TEXT COLLATE "C" NOT NULL,
    github_id BIGINT NOT NULL CHECK (github_id >= 0),
    github_login TEXT NOT NULL,
    name TEXT NOT NULL,
    created_at_ms BIGINT NOT NULL CHECK (created_at_ms >= 0),
    last_used_at_ms BIGINT CHECK (last_used_at_ms >= 0),
    UNIQUE (github_id, id)
);
