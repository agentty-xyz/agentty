-- A project's standing decisions, as "Standing decisions" and "Storage" in
-- `docs/sync.md` describe: the owner's answer to every question of one
-- topic, at most one per topic, with its text, who set it, and when.
-- Revoking a decision deletes its row; the event log keeps the history.
--
-- The migration creates the empty `standing_decisions` table, whose primary
-- key keeps one decision per project and topic and whose foreign key keeps
-- it in its project, and admits the two new event kinds: `decision_set` and
-- `decision_revoked`, which, like the events of a project's repositories,
-- name neither a task nor a milestone. No existing row changes. It waits at
-- most five seconds for the events table's lock, so a long transaction
-- fails the start, which the platform retries, instead of stalling every
-- write behind it. An image older than this migration keeps working against
-- the new table, which it ignores, but cannot read an event of the new
-- kinds, which is why the platform deploys first.

SET LOCAL lock_timeout = '5s';

CREATE TABLE standing_decisions (
    project_id BIGINT NOT NULL,
    topic TEXT COLLATE "C" NOT NULL,
    text TEXT NOT NULL,
    set_by TEXT NOT NULL,
    set_at_ms BIGINT NOT NULL,
    CONSTRAINT standing_decisions_pkey PRIMARY KEY (project_id, topic),
    CONSTRAINT standing_decisions_project FOREIGN KEY (project_id) REFERENCES projects (id),
    CONSTRAINT standing_decisions_topic CHECK (
        topic IN (
            'merge',
            'takeover',
            'dependency_bump',
            'data_deletion',
            'spending',
            'release',
            'public_api_break'
        )
    ),
    CONSTRAINT standing_decisions_text CHECK (char_length(text) BETWEEN 1 AND 2000),
    CONSTRAINT standing_decisions_set_at CHECK (set_at_ms >= 0)
);

ALTER TABLE events
    DROP CONSTRAINT events_names_something,
    ADD CONSTRAINT events_names_something CHECK (
        (task_number IS NULL AND milestone_id IS NULL)
        = (kind IN (
            'project_repository_added',
            'project_repository_removed',
            'decision_set',
            'decision_revoked'
        ))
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
            'milestone_moved',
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
            'task_human_input_set',
            'human_input_recorded',
            'project_repository_added',
            'project_repository_removed',
            'decision_set',
            'decision_revoked'
        )
    );
