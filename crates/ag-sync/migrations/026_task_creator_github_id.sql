-- A task's creator by GitHub identifier, as "Storage" in `docs/sync.md`
-- describes: `created_by` is a login, which cannot find an account, and a
-- notice to the creator needs one.
--
-- Every existing task whose creator's login resolves to a member of its
-- project gets that member's identifier, resolved as `0002_project_owner.sql`
-- resolved a project's owner: a login names the identifier of its most recent
-- row in `claims` (by when the claim was taken) and `tokens` (by when the
-- token was created), compared without regard to case, and the larger
-- identifier among equally recent rows. The identifier is kept only when it
-- has a row in `project_members` of the task's project; a login that is in
-- neither table, or that its latest holder is not a member of the project,
-- leaves the task null, because a login another account took over must not
-- name the wrong person.
--
-- The migration only adds one nullable column with no default and a check
-- that reads every row once, and then fills only the rows still null, so
-- running its statements again changes nothing more. It rewrites no other
-- value and deletes no row. It waits at most five seconds for the table's lock,
-- so a long transaction fails the start, which the platform retries, instead
-- of stalling every write behind it. An image older than this migration names
-- the columns it reads and writes, so it keeps working against the new one; it
-- ignores the column.

SET LOCAL lock_timeout = '5s';

ALTER TABLE tasks
    ADD COLUMN IF NOT EXISTS created_by_github_id BIGINT
        CONSTRAINT tasks_created_by_github_id CHECK (created_by_github_id >= 0);

WITH logins AS (
    SELECT github_login, github_id, claimed_at_ms AS at_ms FROM claims
    UNION ALL
    SELECT github_login, github_id, created_at_ms AS at_ms FROM tokens
),
resolved AS (
    SELECT
        tasks.project_id,
        tasks.number,
        (
            SELECT logins.github_id
            FROM logins
            WHERE lower(logins.github_login) = lower(tasks.created_by)
            ORDER BY logins.at_ms DESC, logins.github_id DESC
            LIMIT 1
        ) AS github_id
    FROM tasks
    WHERE tasks.created_by_github_id IS NULL
)
UPDATE tasks
SET created_by_github_id = resolved.github_id
FROM resolved
WHERE tasks.project_id = resolved.project_id
    AND tasks.number = resolved.number
    AND EXISTS (
        SELECT 1
        FROM project_members
        WHERE project_members.project_id = tasks.project_id
            AND project_members.github_id = resolved.github_id
    );
