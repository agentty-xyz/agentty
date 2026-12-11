-- A project's ideas, as "Ideas" and "Storage" in `docs/sync.md` describe: the
-- free-form text a member submits, the state it passes through while a
-- planner turns it into a proposal, and the proposal itself. A project takes
-- at most 20 ideas per UTC day, counted over `submitted_at_ms`.
--
-- The migration creates the empty `ideas` table, whose primary key names an
-- idea by its project and identifier and whose foreign key keeps it in its
-- project, with the checks that keep each state's columns together, among
-- them the `failure` and `proposal` columns the planner fills, and the index
-- `ideas_by_day` for the day's count. It admits the new event kind
-- `idea_submitted`, which, like the events of a project's repositories and
-- decisions, names neither a task nor a milestone. No existing row changes. It waits at most five seconds for
-- the events table's lock, so a long transaction fails the start, which the
-- platform retries, instead of stalling every write behind it. An image
-- older than this migration keeps working against the new table, which it
-- ignores, but cannot read an event of the new kinds, which is why the
-- platform deploys first.

SET LOCAL lock_timeout = '5s';

CREATE TABLE ideas (
    project_id BIGINT NOT NULL,
    id TEXT COLLATE "C" NOT NULL,
    submitter TEXT NOT NULL,
    text TEXT NOT NULL,
    state TEXT COLLATE "C" NOT NULL,
    failure TEXT,
    proposal JSONB,
    submitted_at_ms BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    CONSTRAINT ideas_pkey PRIMARY KEY (project_id, id),
    CONSTRAINT ideas_project FOREIGN KEY (project_id) REFERENCES projects (id),
    CONSTRAINT ideas_text CHECK (char_length(text) BETWEEN 1 AND 4000),
    CONSTRAINT ideas_state CHECK (
        state IN ('submitted', 'planning', 'proposed', 'failed', 'accepted', 'rejected')
    ),
    CONSTRAINT ideas_failure CHECK (
        CASE state
            WHEN 'failed' THEN failure IS NOT NULL AND char_length(failure) BETWEEN 1 AND 300
            ELSE failure IS NULL
        END
    ),
    CONSTRAINT ideas_proposal CHECK (
        (state IN ('proposed', 'accepted', 'rejected')) = (proposal IS NOT NULL)
    ),
    CONSTRAINT ideas_times CHECK (
        submitted_at_ms >= 0 AND updated_at_ms >= submitted_at_ms
    )
);

CREATE INDEX ideas_by_day ON ideas (project_id, submitted_at_ms);

ALTER TABLE events
    DROP CONSTRAINT events_names_something,
    ADD CONSTRAINT events_names_something CHECK (
        (task_number IS NULL AND milestone_id IS NULL)
        = (kind IN (
            'project_repository_added',
            'project_repository_removed',
            'decision_set',
            'decision_revoked',
            'idea_submitted'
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
            'human_input_withdrawn',
            'project_repository_added',
            'project_repository_removed',
            'decision_set',
            'decision_revoked',
            'idea_submitted'
        )
    );
