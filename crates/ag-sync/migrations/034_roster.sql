-- The roster of a self-hosted Sync: the members an operator names, each with
-- an identifier the database issues and never issues again, whatever
-- happens to the row. That identifier is the `github_id` of the account the
-- member's tokens act for, and it starts at 2^40, above every identifier
-- GitHub gives an account, so a member never acts as an account stored
-- before. A login is held by one member whatever its
-- letter case. The migration only adds: no other row changes.

CREATE TABLE roster_members (
    id BIGINT GENERATED ALWAYS AS IDENTITY (START WITH 1099511627776) PRIMARY KEY,
    login TEXT COLLATE "C" NOT NULL,
    added_at_ms BIGINT NOT NULL,
    CONSTRAINT roster_members_login CHECK (login <> ''),
    CONSTRAINT roster_members_added_at CHECK (added_at_ms >= 0)
);

CREATE UNIQUE INDEX roster_members_login_key ON roster_members (lower(login));
