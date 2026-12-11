-- Each member row carries its project's key, as "Members" in `docs/sync.md`
-- describes: an account is a member of at most one project with a key, so a
-- key names one project for each account, and a surface finds that project
-- through the account's row that carries the key.
--
-- `project_members_project_key` keeps every row's key equal to its project's,
-- which needs `projects_id_key`; `project_members_account_key` allows one row
-- per account and key, and reads an account's project by its key.
--
-- Every row stored before gets its project's key. Until now only a project's
-- creation added a row, its owner's, and a key is unique among its owner's
-- projects, so no account holds two rows with one key. Were one to, building
-- the unique index would fail, the migration would change nothing, and Sync
-- would not start. No other row changes.

ALTER TABLE projects ADD CONSTRAINT projects_id_key UNIQUE (id, key);

ALTER TABLE project_members ADD COLUMN project_key TEXT COLLATE "C";

UPDATE project_members m
SET project_key = p.key
FROM projects p
WHERE p.id = m.project_id;

ALTER TABLE project_members
    ALTER COLUMN project_key SET NOT NULL,
    ADD CONSTRAINT project_members_project_key FOREIGN KEY (project_id, project_key)
        REFERENCES projects (id, key),
    ADD CONSTRAINT project_members_account_key UNIQUE (github_id, project_key);
