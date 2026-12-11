-- No two projects share a key, whichever accounts own them, as "Projects"
-- in `docs/sync.md` describes: a key names at most one project, and a
-- surface finds it, then the asking account's member row.
--
-- `projects_key` keeps keys unique and replaces `projects_owner_key`, which
-- it implies. The copy of each project's key that member rows carried, with
-- its foreign key `project_members_project_key`, the unique index
-- `project_members_account_key` that kept an account to one project per
-- key, and `projects_id_key`, which only that foreign key needed, are
-- dropped. Dropping the column loses nothing: it only repeated the key the
-- project's row keeps.
--
-- Two projects that share a key are two owners' work that no key could name
-- apart, so the migration refuses to run while any do, naming their keys;
-- it locks both tables first, so no project is created between the check
-- and the index. It runs in one transaction, so a refusal changes nothing.
-- No other row changes, and an image older than this migration refuses to
-- start against a database that ran it.

LOCK TABLE projects, project_members IN ACCESS EXCLUSIVE MODE;

DO $$
DECLARE
    keys TEXT;
BEGIN
    SELECT string_agg(shared.key, ', ' ORDER BY shared.key)
    INTO keys
    FROM (SELECT key FROM projects GROUP BY key HAVING count(*) > 1) AS shared;

    IF keys IS NOT NULL THEN
        RAISE EXCEPTION
            'projects share the keys %; keys must be unique across accounts, so give all but one of each a new key, then start Sync again',
            keys;
    END IF;
END
$$;

ALTER TABLE project_members
    DROP CONSTRAINT project_members_account_key,
    DROP CONSTRAINT project_members_project_key,
    DROP COLUMN project_key;

ALTER TABLE projects
    DROP CONSTRAINT projects_id_key,
    DROP CONSTRAINT projects_owner_key,
    ADD CONSTRAINT projects_key UNIQUE (key);
