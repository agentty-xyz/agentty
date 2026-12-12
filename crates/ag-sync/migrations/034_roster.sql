-- The roster of a self-hosted Sync: the members an operator names, each with
-- an identifier the database issues and never issues again, whatever
-- happens to the row. That identifier is the `github_id` of the account the
-- member's tokens act for. A login is held by one member whatever its
-- letter case. The migration only adds: no other row changes.

CREATE TABLE roster_members (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    login TEXT COLLATE "C" NOT NULL,
    added_at_ms BIGINT NOT NULL,
    CONSTRAINT roster_members_login CHECK (login <> ''),
    CONSTRAINT roster_members_added_at CHECK (added_at_ms >= 0)
);

CREATE UNIQUE INDEX roster_members_login_key ON roster_members (lower(login));
