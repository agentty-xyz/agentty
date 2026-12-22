-- The account that created each project, which no later change of its owner
-- touches, so that a count of what an account created cannot be dodged by
-- handing a project away. Every project already there was created by the
-- account that owns it now, the best the record has. The check is added
-- unvalidated and then validated, which checks the rows already there; the
-- backfill is the only change to an existing row.

ALTER TABLE projects ADD COLUMN created_by_github_id BIGINT;

UPDATE projects SET created_by_github_id = owner_github_id WHERE created_by_github_id IS NULL;

ALTER TABLE projects ALTER COLUMN created_by_github_id SET NOT NULL;

ALTER TABLE projects ADD CONSTRAINT projects_created_by_github_id CHECK (created_by_github_id >= 0) NOT VALID;
ALTER TABLE projects VALIDATE CONSTRAINT projects_created_by_github_id;

CREATE INDEX projects_by_creator ON projects (created_by_github_id, created_at_ms);
