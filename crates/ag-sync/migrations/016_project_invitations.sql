-- A project's pending invitations, as "Invitations" in `docs/sync.md`
-- describes: the owner invites an account by its GitHub identifier, and the
-- invitee accepts, which makes it a member, or declines. An invitation is
-- pending until it expires, 14 days after it was made or renewed; an
-- accepted, declined, or revoked one is deleted.
--
-- `project_invitations_one_per_account` keeps one invitation per project and
-- invitee; `project_invitations_by_account` reads an invitee's invitations.
--
-- The migration only adds: an empty table and its indexes. No row changes,
-- and an image older than this migration refuses to start against a
-- database that ran it.

CREATE TABLE project_invitations (
    id TEXT COLLATE "C" NOT NULL,
    project_id BIGINT NOT NULL,
    github_id BIGINT NOT NULL,
    invited_by BIGINT NOT NULL,
    invited_at_ms BIGINT NOT NULL,
    expires_at_ms BIGINT NOT NULL,
    CONSTRAINT project_invitations_pkey PRIMARY KEY (id),
    CONSTRAINT project_invitations_project FOREIGN KEY (project_id) REFERENCES projects (id),
    CONSTRAINT project_invitations_id CHECK (id ~ '^inv_[0-9a-f]{24}$'),
    CONSTRAINT project_invitations_github_id CHECK (github_id >= 0),
    CONSTRAINT project_invitations_invited_by CHECK (invited_by >= 0),
    CONSTRAINT project_invitations_invited_at CHECK (invited_at_ms >= 0),
    CONSTRAINT project_invitations_expiry CHECK (expires_at_ms > invited_at_ms),
    CONSTRAINT project_invitations_one_per_account UNIQUE (project_id, github_id)
);

CREATE INDEX project_invitations_by_account ON project_invitations (github_id);
