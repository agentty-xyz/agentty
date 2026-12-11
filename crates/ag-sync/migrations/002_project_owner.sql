-- Projects belong to accounts, as `docs/sync.md` describes: a project's owner
-- is the GitHub identifier of the account that created it, and its key is
-- unique among the owner's projects only. The tables that name a project
-- refer to it by `projects.id`, an identifier only the store sees, so the
-- owner and the key are kept once, on the project's row.
--
-- The migration runs in one transaction and deletes no row.

ALTER TABLE projects
    ADD COLUMN id BIGINT GENERATED ALWAYS AS IDENTITY,
    ADD COLUMN owner_github_id BIGINT CHECK (owner_github_id >= 0);

-- Every existing project goes to the account that created it: the actor of
-- its earliest event, by login. A login names the GitHub identifier of its
-- most recent row in `claims` (by when the claim was taken) and `tokens` (by
-- when the token was created), compared without regard to case, as GitHub
-- compares logins, and the larger identifier among equally recent rows.
--
-- A project whose creator cannot be told that way, because it has no event or
-- its first actor's login is in neither table, goes to the account of the
-- oldest token. When there is no token either, the project is kept with owner
-- 0, which no GitHub account has: it is listed for nobody until an operator
-- gives it an owner, and nothing of it is lost.
WITH logins AS (
    SELECT github_login, github_id, claimed_at_ms AS at_ms FROM claims
    UNION ALL
    SELECT github_login, github_id, created_at_ms AS at_ms FROM tokens
),
first_actors AS (
    SELECT DISTINCT ON (project_key) project_key, actor
    FROM events
    ORDER BY project_key, seq
),
creators AS (
    SELECT
        first_actors.project_key,
        (
            SELECT logins.github_id
            FROM logins
            WHERE lower(logins.github_login) = lower(first_actors.actor)
            ORDER BY logins.at_ms DESC, logins.github_id DESC
            LIMIT 1
        ) AS github_id
    FROM first_actors
),
oldest_token AS (
    SELECT github_id FROM tokens ORDER BY created_at_ms, id LIMIT 1
)
UPDATE projects
SET owner_github_id = coalesce(
    (SELECT creators.github_id FROM creators WHERE creators.project_key = projects.key),
    (SELECT oldest_token.github_id FROM oldest_token),
    0
);

ALTER TABLE projects ALTER COLUMN owner_github_id SET NOT NULL;

ALTER TABLE tasks ADD COLUMN project_id BIGINT;
UPDATE tasks SET project_id = projects.id FROM projects WHERE projects.key = tasks.project_key;

ALTER TABLE claims ADD COLUMN project_id BIGINT;
UPDATE claims SET project_id = projects.id FROM projects WHERE projects.key = claims.project_key;

ALTER TABLE events ADD COLUMN project_id BIGINT;
UPDATE events SET project_id = projects.id FROM projects WHERE projects.key = events.project_key;

-- Dropping a `project_key` column also drops the primary key, the foreign
-- keys, and the indexes that include it; they are made again below over
-- `project_id`. The key itself stays on the project's row.
ALTER TABLE events DROP COLUMN project_key;
ALTER TABLE claims DROP COLUMN project_key;
ALTER TABLE tasks DROP COLUMN project_key;

ALTER TABLE projects
    DROP CONSTRAINT projects_pkey,
    ADD PRIMARY KEY (id),
    ADD CONSTRAINT projects_owner_key UNIQUE (owner_github_id, key);

ALTER TABLE tasks
    ALTER COLUMN project_id SET NOT NULL,
    ADD PRIMARY KEY (project_id, number),
    ADD FOREIGN KEY (project_id) REFERENCES projects (id),
    ADD FOREIGN KEY (project_id, parent) REFERENCES tasks (project_id, number);

CREATE INDEX tasks_by_parent ON tasks (project_id, parent) WHERE parent IS NOT NULL;

CREATE INDEX tasks_closed_latest ON tasks (project_id, closed_at_ms DESC, number DESC)
    WHERE status <> 'open';

ALTER TABLE claims
    ALTER COLUMN project_id SET NOT NULL,
    ADD FOREIGN KEY (project_id, task_number) REFERENCES tasks (project_id, number);

-- At most one live claim per task.
CREATE UNIQUE INDEX claims_one_live_per_task ON claims (project_id, task_number)
    WHERE ended_at_ms IS NULL;

ALTER TABLE events
    ALTER COLUMN project_id SET NOT NULL,
    ADD PRIMARY KEY (project_id, seq),
    ADD FOREIGN KEY (project_id) REFERENCES projects (id),
    ADD FOREIGN KEY (project_id, task_number) REFERENCES tasks (project_id, number);

CREATE INDEX events_by_task ON events (project_id, task_number, seq);
