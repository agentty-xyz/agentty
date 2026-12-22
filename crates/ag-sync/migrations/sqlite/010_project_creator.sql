-- The account that created each project, which no later change of its owner
-- touches. Every project already there was created by the account that owns
-- it now, the best the record has, so the column starts as the owner and the
-- backfill is the only change to an existing row. The identifier is stored by
-- its bits like every other.

ALTER TABLE project ADD COLUMN created_by INTEGER NOT NULL DEFAULT 0;

UPDATE project SET created_by = owner WHERE created_by = 0;

CREATE INDEX project_by_creator ON project (created_by, created_at_ms);
