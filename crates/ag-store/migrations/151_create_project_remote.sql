-- The remote the user confirmed for a project: the address its sessions fetch
-- from, and the addresses their pushes go to, one per line, every local path
-- made absolute. Only a user's confirmation writes a row, never a read of a
-- repository's configuration, which an agent can change; a project the user
-- has not confirmed a remote for has no row. A session holds a record of its
-- own (`session.remote_fetch_url` and its siblings) and publishes only once
-- that record is confirmed, either because it equals this row when the
-- session starts or because the user confirmed it. Rows disappear with their
-- project.
CREATE TABLE project_remote (
    project_id INTEGER PRIMARY KEY NOT NULL REFERENCES project(id) ON DELETE CASCADE,
    fetch_url TEXT NOT NULL CHECK (length(trim(fetch_url)) > 0),
    push_urls TEXT NOT NULL,
    confirmed_at INTEGER NOT NULL
);
