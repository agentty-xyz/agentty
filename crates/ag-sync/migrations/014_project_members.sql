-- A project's members, as "Members" in `docs/sync.md` describes: the
-- accounts that may read and change it, each with its role, the account that
-- added it, and when. Every read and write finds its project only through the
-- asking account's row here.
--
-- A project has exactly one `owner` row, which `project_members_one_owner`
-- keeps unique; `project_members_by_account` reads an account's memberships.
--
-- Every project stored before gets its owner as its `owner` member, added by
-- itself when the project was created, so every owner keeps reaching its
-- projects. The migration otherwise only adds: no other row changes, and an
-- image older than this migration refuses to start against a database that
-- ran it.

CREATE TABLE project_members (
    project_id BIGINT NOT NULL,
    github_id BIGINT NOT NULL,
    role TEXT NOT NULL,
    added_by BIGINT NOT NULL,
    added_at_ms BIGINT NOT NULL,
    CONSTRAINT project_members_pkey PRIMARY KEY (project_id, github_id),
    CONSTRAINT project_members_project FOREIGN KEY (project_id) REFERENCES projects (id),
    CONSTRAINT project_members_github_id CHECK (github_id >= 0),
    CONSTRAINT project_members_role CHECK (role IN ('owner', 'member')),
    CONSTRAINT project_members_added_by CHECK (added_by >= 0),
    CONSTRAINT project_members_added_at CHECK (added_at_ms >= 0)
);

CREATE UNIQUE INDEX project_members_one_owner ON project_members (project_id)
    WHERE role = 'owner';

CREATE INDEX project_members_by_account ON project_members (github_id, project_id);

INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms)
SELECT id, owner_github_id, 'owner', owner_github_id, created_at_ms
FROM projects;
