-- What the questions of a project came to: the decisions it keeps, a person's,
-- an agent's, or, as a rule, the owner's guidance, which decision settles a
-- task's forecast, whether agents decide in a project, and the digests that
-- tell an owner what agents decided, with how each delivery went. After a
-- decision is inserted only `ended_seq` and its vector change.
--
-- Each task whose recorded answer is a person's and no older than its forecast
-- starts with that answer as a `person` decision, named by the task's latest
-- `human_input_recorded`. The account's identifier was not kept with the
-- answer, so it stays null. An answer a standing decision gave, and one older
-- than the forecast, get none. No answer, event, or standing decision changes:
-- `tasks.decided_seq` is new. Each constraint on a table that exists is added
-- unvalidated and then validated, which checks the rows already there.

ALTER TABLE events DROP CONSTRAINT events_kind_check;
ALTER TABLE events ADD CONSTRAINT events_kind_check CHECK (kind = ANY (ARRAY['task_created', 'task_claimed', 'claim_taken_over', 'note_added', 'claim_released', 'task_finished', 'task_canceled', 'milestone_created', 'milestone_edited', 'milestone_moved', 'milestone_urgency_changed', 'milestone_dependency_added', 'milestone_dependency_removed', 'milestone_done', 'milestone_canceled', 'milestone_reopened', 'task_milestone_set', 'task_milestone_cleared', 'task_dependency_added', 'task_dependency_removed', 'task_blocked', 'task_unblocked', 'task_link_added', 'task_link_removed', 'task_kind_changed', 'task_edited', 'task_repository_set', 'task_human_input_set', 'human_input_recorded', 'human_input_withdrawn', 'project_repository_added', 'project_repository_removed', 'decision_set', 'decision_revoked', 'idea_submitted', 'idea_proposed', 'idea_failed', 'idea_accepted', 'idea_rejected', 'time_box_passed', 'review_schedule_set', 'review_schedule_removed', 'review_recorded', 'decision_recorded', 'agents_decide_set', 'rule_set', 'rule_revoked'])) NOT VALID;
ALTER TABLE events VALIDATE CONSTRAINT events_kind_check;

ALTER TABLE events DROP CONSTRAINT events_names_something;
ALTER TABLE events ADD CONSTRAINT events_names_something CHECK (
    (task_number IS NULL AND milestone_id IS NULL)
    = (kind = ANY (ARRAY['project_repository_added', 'project_repository_removed', 'decision_set', 'decision_revoked', 'idea_submitted', 'idea_proposed', 'idea_failed', 'idea_accepted', 'idea_rejected', 'agents_decide_set', 'rule_set', 'rule_revoked']))
) NOT VALID;
ALTER TABLE events VALIDATE CONSTRAINT events_names_something;

CREATE TABLE decisions (
    project_id BIGINT NOT NULL,
    seq BIGINT NOT NULL,
    task_number BIGINT,
    basis TEXT COLLATE "C" NOT NULL,
    topic TEXT COLLATE "C",
    question TEXT NOT NULL,
    options TEXT[] DEFAULT '{}'::TEXT[] NOT NULL,
    choice TEXT NOT NULL,
    reason TEXT,
    undo TEXT,
    by_login TEXT NOT NULL,
    by_github_id BIGINT,
    session TEXT,
    at_ms BIGINT NOT NULL,
    source_seq BIGINT,
    ended_seq BIGINT,
    embedding VECTOR,
    embedding_model TEXT,
    CONSTRAINT decisions_pkey PRIMARY KEY (project_id, seq),
    CONSTRAINT decisions_event FOREIGN KEY (project_id, seq) REFERENCES events (project_id, seq),
    CONSTRAINT decisions_ended_event FOREIGN KEY (project_id, ended_seq) REFERENCES events (project_id, seq),
    CONSTRAINT decisions_source FOREIGN KEY (project_id, source_seq) REFERENCES decisions (project_id, seq),
    CONSTRAINT decisions_task FOREIGN KEY (project_id, task_number) REFERENCES tasks (project_id, number),
    CONSTRAINT decisions_basis CHECK (basis = ANY (ARRAY['person', 'agent', 'rule'])),
    CONSTRAINT decisions_names_task CHECK (task_number IS NOT NULL OR basis = 'rule'),
    CONSTRAINT decisions_topic CHECK (topic = ANY (ARRAY['merge', 'takeover', 'dependency_bump', 'data_deletion', 'spending', 'release', 'public_api_break'])),
    CONSTRAINT decisions_question CHECK (char_length(question) BETWEEN 1 AND 200),
    CONSTRAINT decisions_options CHECK (
        CASE basis
            WHEN 'agent' THEN cardinality(options) BETWEEN 2 AND 5 AND choice = ANY (options)
            ELSE cardinality(options) = 0
        END
    ),
    CONSTRAINT decisions_choice CHECK (
        char_length(choice) BETWEEN 1 AND
        CASE basis
            WHEN 'agent' THEN 500
            WHEN 'rule' THEN 300
            ELSE 2000
        END
    ),
    CONSTRAINT decisions_reason CHECK (char_length(reason) BETWEEN 1 AND 1000),
    CONSTRAINT decisions_undo CHECK (char_length(undo) BETWEEN 1 AND 1000),
    CONSTRAINT decisions_agent_says CHECK (basis <> 'agent' OR (reason IS NOT NULL AND undo IS NOT NULL)),
    CONSTRAINT decisions_by CHECK (by_github_id >= 0),
    CONSTRAINT decisions_at CHECK (at_ms >= 0),
    CONSTRAINT decisions_order CHECK (source_seq < seq AND ended_seq > seq),
    CONSTRAINT decisions_source_rule CHECK (source_seq IS NULL OR basis = 'rule'),
    CONSTRAINT decisions_embedding_model CHECK ((embedding IS NULL) = (embedding_model IS NULL))
);

-- Serves the decisions of one task.
CREATE INDEX decisions_by_task ON decisions (project_id, task_number, seq);

-- Serves the live decisions, and the live rules among them.
CREATE INDEX decisions_live ON decisions (project_id, basis, seq) WHERE ended_seq IS NULL;

INSERT INTO decisions (project_id, seq, task_number, basis, topic, question, choice, by_login, session, at_ms)
SELECT t.project_id, e.seq, t.number, 'person', t.human_input_topic, t.human_input_what, t.human_input_text, t.human_input_by, e.session, t.human_input_at_ms
FROM tasks t
JOIN LATERAL (
    SELECT seq, session FROM events
    WHERE project_id = t.project_id AND task_number = t.number AND kind = 'human_input_recorded'
    ORDER BY seq DESC
    LIMIT 1
) e ON true
WHERE t.human_input_text IS NOT NULL
    AND t.human_input_what IS NOT NULL
    AND t.human_input_decision IS NULL
    AND t.human_input_at_ms >= t.human_input_set_at_ms;

ALTER TABLE tasks ADD COLUMN decided_seq BIGINT;

UPDATE tasks t SET decided_seq = d.seq FROM decisions d WHERE d.project_id = t.project_id AND d.task_number = t.number;

ALTER TABLE tasks ADD CONSTRAINT tasks_decided FOREIGN KEY (project_id, decided_seq) REFERENCES decisions (project_id, seq) NOT VALID;
ALTER TABLE tasks VALIDATE CONSTRAINT tasks_decided;

-- With no recorded input the decision is an agent's, which settles no forecast
-- that needs a person.
ALTER TABLE tasks ADD CONSTRAINT tasks_decided_forecast CHECK (
    decided_seq IS NULL
    OR (
        COALESCE(human_input_level, 'none') <> 'none'
        AND human_input_decision IS NULL
        AND (
            human_input_text IS NOT NULL
            OR NOT (
                human_input_level = 'required'
                OR human_input_kind = ANY (ARRAY['access', 'manual_action'])
                OR COALESCE(human_input_topic = ANY (ARRAY['data_deletion', 'spending', 'release', 'public_api_break']), false)
            )
        )
    )
) NOT VALID;
ALTER TABLE tasks VALIDATE CONSTRAINT tasks_decided_forecast;

ALTER TABLE projects ADD COLUMN agents_decide BOOLEAN DEFAULT true NOT NULL;

CREATE TABLE decision_digests (
    project_id BIGINT NOT NULL,
    through_seq BIGINT NOT NULL,
    status TEXT COLLATE "C" NOT NULL,
    outcome TEXT COLLATE "C",
    attempts BIGINT NOT NULL,
    due_at_ms BIGINT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    CONSTRAINT decision_digests_pkey PRIMARY KEY (project_id, through_seq),
    CONSTRAINT decision_digests_decision FOREIGN KEY (project_id, through_seq) REFERENCES decisions (project_id, seq),
    CONSTRAINT decision_digests_attempts CHECK (attempts >= 0),
    CONSTRAINT decision_digests_outcome CHECK (COALESCE(
CASE status
    WHEN 'sent' THEN (outcome = 'sent')
    WHEN 'skipped' THEN (outcome = ANY (ARRAY['no_address', 'opted_out', 'not_eligible', 'unconfigured']))
    ELSE (outcome IS NULL)
END, false)),
    CONSTRAINT decision_digests_status CHECK (status = ANY (ARRAY['pending', 'sent', 'skipped', 'obsolete', 'failed'])),
    CONSTRAINT decision_digests_times CHECK (due_at_ms >= 0 AND created_at_ms >= 0 AND updated_at_ms >= created_at_ms)
);

-- Serves the read of the digests that are due.
CREATE INDEX decision_digests_due ON decision_digests (due_at_ms) WHERE status = 'pending';
