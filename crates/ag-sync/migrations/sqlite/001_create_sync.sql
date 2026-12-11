-- Sync's record for one machine. Every table is keyed by what the domain
-- names its rows with, and every project's rows carry the project's key,
-- which no other project has. Counts, times, and identifiers are unsigned
-- 64-bit values stored by their bits as `INTEGER`; structured values the
-- domain defines, such as an idea or a task's forecast, are stored as JSON
-- text.

CREATE TABLE project (
    key TEXT NOT NULL PRIMARY KEY,
    owner INTEGER NOT NULL,
    name TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    repositories TEXT NOT NULL
) STRICT;

CREATE TABLE member (
    project TEXT NOT NULL,
    github_id INTEGER NOT NULL,
    added_at_ms INTEGER NOT NULL,
    added_by INTEGER NOT NULL,
    role TEXT NOT NULL,
    PRIMARY KEY (project, github_id)
) STRICT;

CREATE INDEX member_by_account ON member (github_id);

CREATE TABLE invitation (
    project TEXT NOT NULL,
    id TEXT NOT NULL,
    position INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    invitee INTEGER NOT NULL,
    invited_at_ms INTEGER NOT NULL,
    invited_by INTEGER NOT NULL,
    PRIMARY KEY (project, id)
) STRICT;

CREATE INDEX invitation_by_invitee ON invitation (invitee);

CREATE TABLE milestone (
    project TEXT NOT NULL,
    number INTEGER NOT NULL,
    acceptance_criteria TEXT NOT NULL,
    closed_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    criteria_confirmed INTEGER NOT NULL,
    depends_on TEXT NOT NULL,
    first_claimed_at_ms INTEGER,
    goal TEXT NOT NULL,
    position INTEGER NOT NULL,
    status TEXT NOT NULL,
    title TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project, number)
) STRICT;

CREATE TABLE task (
    project TEXT NOT NULL,
    number INTEGER NOT NULL,
    acceptance_criteria TEXT NOT NULL,
    blocked TEXT,
    brief TEXT NOT NULL,
    closed_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    created_by_github_id INTEGER,
    criteria_confirmed INTEGER NOT NULL,
    first_claimed_at_ms INTEGER,
    follows_up INTEGER,
    found_in TEXT,
    human_input TEXT,
    human_input_recorded TEXT,
    kind TEXT NOT NULL,
    milestone INTEGER NOT NULL,
    repository TEXT,
    result_url TEXT,
    status TEXT NOT NULL,
    summary TEXT,
    title TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project, number)
) STRICT;

CREATE TABLE claim (
    project TEXT NOT NULL,
    task INTEGER NOT NULL,
    github_id INTEGER NOT NULL,
    github_login TEXT NOT NULL,
    claimed_at_ms INTEGER NOT NULL,
    last_activity_at_ms INTEGER NOT NULL,
    session TEXT,
    id_hash BLOB NOT NULL,
    PRIMARY KEY (project, task)
) STRICT;

CREATE TABLE dependency (
    project TEXT NOT NULL,
    task INTEGER NOT NULL,
    depends_on INTEGER NOT NULL,
    PRIMARY KEY (project, task, depends_on)
) STRICT;

CREATE TABLE link (
    project TEXT NOT NULL,
    task INTEGER NOT NULL,
    position INTEGER NOT NULL,
    link TEXT NOT NULL,
    PRIMARY KEY (project, task, position)
) STRICT;

-- A task's vector, little-endian `f32` values, with the model that made it.
CREATE TABLE embedding (
    project TEXT NOT NULL,
    task INTEGER NOT NULL,
    model TEXT NOT NULL,
    vector BLOB NOT NULL,
    PRIMARY KEY (project, task)
) STRICT;

CREATE TABLE event (
    project TEXT NOT NULL,
    seq INTEGER NOT NULL,
    actor TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    body TEXT,
    kind TEXT NOT NULL,
    milestone INTEGER,
    session TEXT,
    task INTEGER,
    PRIMARY KEY (project, seq)
) STRICT;

CREATE TABLE decision (
    project TEXT NOT NULL,
    topic TEXT NOT NULL,
    position INTEGER NOT NULL,
    decision TEXT NOT NULL,
    PRIMARY KEY (project, topic)
) STRICT;

CREATE TABLE idea (
    project TEXT NOT NULL,
    id TEXT NOT NULL,
    position INTEGER NOT NULL,
    idea TEXT NOT NULL,
    PRIMARY KEY (project, id)
) STRICT;

CREATE TABLE idea_run (
    project TEXT NOT NULL,
    idea TEXT NOT NULL,
    since_ms INTEGER NOT NULL,
    taken INTEGER NOT NULL,
    PRIMARY KEY (project, idea)
) STRICT;

CREATE TABLE notice (
    project TEXT NOT NULL,
    task INTEGER NOT NULL,
    set_at_ms INTEGER NOT NULL,
    attempts INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    due_at_ms INTEGER NOT NULL,
    outcome TEXT,
    status TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project, task, set_at_ms)
) STRICT;

-- A token is found by the hash of its secret; the secret itself is never
-- stored.
CREATE TABLE token (
    hash BLOB NOT NULL PRIMARY KEY,
    github_id INTEGER NOT NULL,
    github_login TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER,
    id TEXT NOT NULL,
    last_used_at_ms INTEGER,
    name TEXT NOT NULL,
    project_key TEXT
) STRICT;

CREATE INDEX token_by_account ON token (github_id);
