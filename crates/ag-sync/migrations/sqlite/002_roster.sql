-- The roster of a self-hosted Sync: the members an operator names, each with
-- the identifier the store issued: 2^40 plus the number of identifiers issued
-- before it, above every identifier GitHub gives an account. A removed
-- member's row goes, and `roster_counter` keeps that number, so no identifier
-- is issued twice. A member's tokens are rows of `token` whose `github_id` is
-- its identifier.

CREATE TABLE roster (
    id INTEGER NOT NULL PRIMARY KEY,
    added_at_ms INTEGER NOT NULL,
    login TEXT NOT NULL COLLATE NOCASE UNIQUE
) STRICT;

CREATE TABLE roster_counter (
    singleton INTEGER NOT NULL PRIMARY KEY CHECK (singleton = 1),
    issued INTEGER NOT NULL
) STRICT;
