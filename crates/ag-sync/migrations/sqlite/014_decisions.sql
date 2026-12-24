-- The decisions a project keeps, a person's, an agent's, or, as a rule, the
-- owner's guidance, each as JSON as it was recorded, with the event that ended
-- it and the vector of its question beside it; which of them settles a task's
-- forecast; whether agents decide in a project; and the digests that tell an
-- owner what agents decided, with how each delivery went. The table `decision`
-- holds the standing decisions, which answer by topic.
--
-- Each task whose recorded answer is a person's and no older than its forecast
-- starts with that answer as a `person` decision, named by the task's latest
-- `human_input_recorded`. The account's identifier was not kept with the
-- answer, so it stays null. An answer a standing decision gave, and one older
-- than the forecast, get none. No answer, event, or standing decision changes:
-- `task.decided_seq` is new.

CREATE TABLE decision_record (
    project TEXT NOT NULL,
    seq INTEGER NOT NULL,
    record TEXT NOT NULL,
    ended_seq INTEGER,
    model TEXT,
    vector BLOB,
    PRIMARY KEY (project, seq)
) STRICT;

CREATE TABLE decision_digest (
    project TEXT NOT NULL,
    through_seq INTEGER NOT NULL,
    attempts INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    due_at_ms INTEGER NOT NULL,
    outcome TEXT,
    status TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project, through_seq)
) STRICT;

ALTER TABLE project ADD COLUMN agents_decide INTEGER NOT NULL DEFAULT 1;

ALTER TABLE task ADD COLUMN decided_seq INTEGER;

UPDATE task SET decided_seq = (
    SELECT MAX(event.seq) FROM event
    WHERE event.project = task.project AND event.task = task.number AND event.kind = '"human_input_recorded"'
)
WHERE human_input_recorded IS NOT NULL
    AND json_extract(human_input, '$.what') IS NOT NULL
    AND json_extract(human_input_recorded, '$.topic') IS NULL
    AND json_extract(human_input_recorded, '$.at_ms') >= json_extract(human_input, '$.set_at_ms');

INSERT INTO decision_record (project, seq, record)
SELECT task.project, task.decided_seq, json_object(
    'at_ms', json_extract(task.human_input_recorded, '$.at_ms'),
    'basis', 'person',
    'by_login', json_extract(task.human_input_recorded, '$.by'),
    'choice', json_extract(task.human_input_recorded, '$.text'),
    'options', json_array(),
    'question', json_extract(task.human_input, '$.what'),
    'seq', task.decided_seq,
    'session', event.session,
    'task', task.number,
    'topic', json_extract(task.human_input, '$.topic')
)
FROM task
JOIN event ON event.project = task.project AND event.seq = task.decided_seq
WHERE task.decided_seq IS NOT NULL;
