-- Rows the schema before required milestones allows, for the required
-- milestones migration test in `migration_test.rs`, which describes them.
INSERT INTO projects (id, key, name, created_at_ms, next_task_number, next_event_seq,
    owner_github_id, next_milestone_number)
OVERRIDING SYSTEM VALUE
VALUES (1, 'agentty', 'Web', 1, 5, 5, 7, 2), (2, 'agentty', 'API', 2, 3, 3, 9, 1),
    (3, 'agentty', 'Flat', 3, 2, 2, 8, 2), (4, 'web', 'Other web', 4, 4, 5, 7, 2),
    (5, 'scratch', 'Scratch', 5, 2, 2, 10, 1);
INSERT INTO milestones (project_id, number, title, goal, status, created_by, created_at_ms,
    updated_at_ms)
VALUES (1, 1, 'Ship', '', 'open', 'ada', 1, 1), (3, 1, 'Ship', '', 'open', 'ada', 3, 3),
    (4, 1, 'Ship', '', 'open', 'ada', 4, 4);
INSERT INTO tasks (project_id, number, title, brief, status, summary, created_by,
    created_at_ms, updated_at_ms, closed_at_ms, milestone_id)
SELECT t.project_id, t.number, t.title, '', t.status, t.summary, t.created_by,
    t.created_at_ms, t.updated_at_ms, t.closed_at_ms, m.id
FROM (
    VALUES
        (1, 1, 'Board', 'done', 'Drawn', 'cass', 12, 30, 30, false),
        (1, 2, 'Columns', 'open', NULL, 'ada', 13, 13, NULL, true),
        (1, 3, 'Filters', 'canceled', NULL, 'ada', 11, 35, 35, false),
        (1, 4, 'Search', 'done', 'Ranked', 'ada', 14, 50, 50, true),
        (2, 1, 'Tokens', 'done', 'Issued', 'dan', 20, 25, 25, false),
        (2, 2, 'Revoke', 'canceled', NULL, 'eve', 21, 22, 22, false),
        (3, 1, 'Alone', 'open', NULL, 'ada', 24, 24, NULL, true),
        (4, 1, 'Draft', 'done', 'Drafted', 'ada', 40, 41, 41, false),
        (4, 2, 'Polish', 'open', NULL, 'ada', 42, 42, NULL, true),
        (4, 3, 'Again', 'open', NULL, 'ada', 43, 43, NULL, false),
        (5, 1, 'Try', 'open', NULL, 'zed', 50, 50, NULL, false)
) AS t (project_id, number, title, status, summary, created_by, created_at_ms,
    updated_at_ms, closed_at_ms, filed)
LEFT JOIN milestones m ON t.filed AND m.project_id = t.project_id;
UPDATE tasks SET follows_up = 1 WHERE project_id = 4 AND number = 3;
UPDATE tasks SET blocked_reason = 'Waiting', blocked_at_ms = 44
WHERE project_id = 4 AND number = 2;
INSERT INTO task_dependencies (project_id, task_number, depends_on, created_at_ms)
VALUES (1, 2, 1, 13), (4, 3, 2, 43);
INSERT INTO task_links (project_id, task_number, target, label, seq, place)
VALUES (1, 2, 'https://example.com/pull/2', NULL, 2, 0),
    (4, 2, 'https://example.com/pull/9', NULL, 2, 0);
INSERT INTO claims (project_id, task_number, id_hash, github_id, github_login, session,
    claimed_at_ms, last_activity_at_ms, ended_at_ms)
VALUES (1, 2, sha256('clm_web'), 7, 'ada', NULL, 13, 13, NULL),
    (4, 2, sha256('clm_other'), 7, 'ada', NULL, 42, 42, NULL),
    (5, 1, sha256('clm_scratch'), 10, 'zed', 'laptop', 50, 50, NULL);
INSERT INTO events (project_id, seq, task_number, kind, actor, at_ms)
SELECT project_id, number, number, 'task_created', created_by, created_at_ms FROM tasks;
INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, at_ms)
SELECT 4, 4, 2, id, 'task_milestone_set', 'ada', 42 FROM milestones
WHERE project_id = 4;
INSERT INTO tokens (hash, id, github_id, github_login, name, created_at_ms)
VALUES (sha256('ags_scratch'), 'tok_scratch', 10, 'zed', 'laptop', 5);
