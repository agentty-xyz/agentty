-- Rows the schema with task parents allows, for the milestones migration
-- test in `migration_test.rs`, which describes them.
INSERT INTO projects (id, key, name, repository, created_at_ms, next_task_number,
    next_event_seq, owner_github_id)
OVERRIDING SYSTEM VALUE
VALUES
    (1, 'agentty', 'Web', 'github.com/o/web', 1, 11, 13, 7),
    (2, 'api', 'API', NULL, 2, 5, 5, 7),
    (3, 'agentty', 'Flat', NULL, 3, 2, 2, 8),
    (4, 'left', 'Left', NULL, 4, 6, 6, 9),
    (5, 'right', 'Right', NULL, 5, 6, 6, 9);

INSERT INTO tasks (project_id, number, parent, title, brief, status, summary, result_url,
    created_by, created_at_ms, updated_at_ms, closed_at_ms)
VALUES
    (1, 1, NULL, 'Board', 'Draw the board.' || chr(10) || 'Done when it shows.', 'open',
        NULL, NULL, 'ada', 10, 40, NULL),
    (1, 2, 1, 'Columns', '', 'open', NULL, NULL, 'ada', 11, 11, NULL),
    (1, 3, 1, 'Filters', '', 'done', 'Filtered', 'https://example.com/pull/3', 'cass', 12,
        30, 30),
    (1, 4, 2, 'Column widths', '', 'open', NULL, NULL, 'ada', 13, 13, NULL),
    (1, 5, 4, 'Narrow widths', '', 'canceled', NULL, NULL, 'ada', 14, 31, 31),
    (1, 6, NULL, 'Search', 'Rank tasks.', 'done', 'Ranked', NULL, 'cass', 15, 32, 32),
    (1, 7, 6, 'Search ranking', '', 'open', NULL, NULL, 'cass', 16, 33, NULL),
    (1, 8, NULL, 'Login', 'Sign in.', 'canceled', NULL, NULL, 'ada', 17, 34, 34),
    (1, 9, 8, 'Login errors', '', 'canceled', NULL, NULL, 'ada', 18, 35, 35),
    (1, 10, NULL, 'Unrelated', '', 'open', NULL, NULL, 'ada', 19, 19, NULL),
    (2, 1, NULL, 'Tokens', 'Issue tokens.', 'open', NULL, NULL, 'ada', 20, 20, NULL),
    (2, 2, 1, 'Revoke', '', 'open', NULL, NULL, 'ada', 21, 21, NULL),
    (2, 3, 1, 'Rotate', '', 'open', NULL, NULL, 'ada', 22, 22, NULL),
    (2, 4, NULL, 'Docs', '', 'open', NULL, NULL, 'ada', 23, 23, NULL),
    (3, 1, NULL, 'Alone', '', 'open', NULL, NULL, 'ada', 24, 24, NULL),
    (4, 1, NULL, 'Left one', '', 'done', 'Done', NULL, 'ada', 30, 41, 41),
    (4, 2, 1, 'Left two', '', 'done', 'Done', NULL, 'ada', 31, 40, 40),
    (4, 3, NULL, 'Left three', '', 'canceled', NULL, NULL, 'ada', 32, 42, 42),
    (4, 4, 3, 'Left four', '', 'done', 'Done', NULL, 'ada', 33, 43, 43),
    (4, 5, 4, 'Left five', '', 'open', NULL, NULL, 'ada', 34, 34, NULL),
    (5, 1, NULL, 'Right one', '', 'open', NULL, NULL, 'cass', 50, 50, NULL),
    (5, 2, 1, 'Right two', '', 'done', 'Done', NULL, 'cass', 51, 60, 60),
    (5, 3, NULL, 'Right three', '', 'done', 'Done', NULL, 'cass', 52, 62, 62),
    (5, 4, 3, 'Right four', '', 'done', 'Done', NULL, 'cass', 53, 61, 61),
    (5, 5, 4, 'Right five', '', 'canceled', NULL, NULL, 'cass', 54, 63, 63);

INSERT INTO claims (project_id, task_number, id_hash, github_id, github_login, session,
    claimed_at_ms, last_activity_at_ms, ended_at_ms)
VALUES
    (1, 1, sha256('clm_board'), 7, 'ada', 'studio', 40, 40, NULL),
    (1, 7, sha256('clm_search'), 7, 'cass', NULL, 33, 33, NULL),
    (1, 3, sha256('clm_filters'), 7, 'cass', NULL, 20, 25, 30);

INSERT INTO events (project_id, seq, task_number, kind, actor, session, body, at_ms)
VALUES
    (1, 1, 1, 'task_created', 'ada', NULL, NULL, 10),
    (1, 2, 2, 'task_created', 'ada', NULL, NULL, 11),
    (1, 3, 3, 'task_created', 'cass', NULL, NULL, 12),
    (1, 4, 4, 'task_created', 'ada', NULL, NULL, 13),
    (1, 5, 5, 'task_created', 'ada', NULL, NULL, 14),
    (1, 6, 6, 'task_created', 'cass', NULL, NULL, 15),
    (1, 7, 7, 'task_created', 'cass', NULL, NULL, 16),
    (1, 8, 8, 'task_created', 'ada', NULL, NULL, 17),
    (1, 9, 9, 'task_created', 'ada', NULL, NULL, 18),
    (1, 10, 3, 'task_finished', 'cass', NULL, 'Filtered', 30),
    (1, 11, 7, 'task_claimed', 'cass', NULL, NULL, 33),
    (1, 12, 1, 'note_added', 'ada', 'studio', 'Halfway', 40),
    (2, 1, 1, 'task_created', 'ada', NULL, NULL, 20),
    (2, 2, 2, 'task_created', 'ada', NULL, NULL, 21),
    (2, 3, 3, 'task_created', 'ada', NULL, NULL, 22),
    (2, 4, 4, 'task_created', 'ada', NULL, NULL, 23),
    (3, 1, 1, 'task_created', 'ada', NULL, NULL, 24),
    (4, 1, 1, 'task_created', 'ada', NULL, NULL, 30),
    (4, 2, 2, 'task_created', 'ada', NULL, NULL, 31),
    (4, 3, 3, 'task_created', 'ada', NULL, NULL, 32),
    (4, 4, 4, 'task_created', 'ada', NULL, NULL, 33),
    (4, 5, 5, 'task_created', 'ada', NULL, NULL, 34),
    (5, 1, 1, 'task_created', 'cass', NULL, NULL, 50),
    (5, 2, 2, 'task_created', 'cass', NULL, NULL, 51),
    (5, 3, 3, 'task_created', 'cass', NULL, NULL, 52),
    (5, 4, 4, 'task_created', 'cass', NULL, NULL, 53),
    (5, 5, 5, 'task_created', 'cass', NULL, NULL, 54);
