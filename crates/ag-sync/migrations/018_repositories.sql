-- A project's repositories and the repository each task names, as
-- "Repositories" in `docs/sync.md` describes: a project lists the GitHub
-- repositories its work is done in, as `owner/name`, in the order they were
-- added, and a task names one of them, or none.
--
-- Each project's `repository` becomes the first entry of its
-- `repositories`: a leading `https://github.com/`, `http://github.com/`,
-- `github.com/`, or `git@github.com:` is dropped without regard to case, then a
-- trailing `.git` and `/`, so a value naming another host stays invalid. A value that does not become a valid name that way is a repository
-- the list cannot hold, so the migration refuses to run while any project
-- has one, naming their keys; it locks the table first, so no project
-- changes between the check and the copy. It runs in one transaction, so a
-- refusal changes nothing. Otherwise it drops `repository`, which loses
-- nothing, since `repositories` holds what it held.
--
-- Every task names no repository. The events' checks admit the three new
-- kinds, and an event names neither a task nor a milestone exactly when it
-- records a change of the project's repositories. No other row changes, and
-- an image older than this migration refuses to start against a database
-- that ran it.

LOCK TABLE projects IN ACCESS EXCLUSIVE MODE;

CREATE TEMPORARY TABLE converted_repositories ON COMMIT DROP AS
SELECT
    id,
    key,
    regexp_replace(
        regexp_replace(
            btrim(repository),
            '^((https?://)?github\.com/|git@github\.com:)',
            '',
            'i'
        ),
        '(\.git)?/*$',
        '',
        'i'
    ) AS name
FROM projects
WHERE repository IS NOT NULL AND btrim(repository) <> '';

DO $$
DECLARE
    keys TEXT;
BEGIN
    SELECT string_agg(key, ', ' ORDER BY key)
    INTO keys
    FROM converted_repositories
    WHERE name !~ '^[A-Za-z0-9][A-Za-z0-9-]{0,38}/[A-Za-z0-9._-]{1,100}$'
        OR split_part(name, '/', 2) IN ('.', '..');

    IF keys IS NOT NULL THEN
        RAISE EXCEPTION
            'the projects % name a repository that is not a GitHub owner/name; correct each one''s repository, then start Sync again',
            keys;
    END IF;
END
$$;

ALTER TABLE projects
    ADD COLUMN repositories TEXT[] NOT NULL DEFAULT '{}',
    ADD CONSTRAINT projects_repositories_max CHECK (cardinality(repositories) <= 20);

UPDATE projects p
SET repositories = ARRAY[c.name]
FROM converted_repositories c
WHERE c.id = p.id;

ALTER TABLE projects DROP COLUMN repository;

ALTER TABLE tasks ADD COLUMN repository TEXT;

ALTER TABLE events
    DROP CONSTRAINT events_names_something,
    ADD CONSTRAINT events_names_something CHECK (
        (task_number IS NULL AND milestone_id IS NULL)
        = (kind IN ('project_repository_added', 'project_repository_removed'))
    ),
    DROP CONSTRAINT events_kind_check,
    ADD CONSTRAINT events_kind_check CHECK (
        kind IN (
            'task_created',
            'task_claimed',
            'claim_taken_over',
            'note_added',
            'claim_released',
            'task_finished',
            'task_canceled',
            'milestone_created',
            'milestone_edited',
            'milestone_urgency_changed',
            'milestone_dependency_added',
            'milestone_dependency_removed',
            'milestone_done',
            'milestone_canceled',
            'milestone_reopened',
            'task_milestone_set',
            'task_milestone_cleared',
            'task_dependency_added',
            'task_dependency_removed',
            'task_blocked',
            'task_unblocked',
            'task_link_added',
            'task_link_removed',
            'task_kind_changed',
            'task_edited',
            'task_repository_set',
            'project_repository_added',
            'project_repository_removed'
        )
    );
