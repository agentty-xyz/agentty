-- A milestone's dependencies, as "Milestones" in `docs/sync.md` describes:
-- the milestones of its project whose work must be done before its own can
-- land. A change appends `milestone_dependency_added` or
-- `milestone_dependency_removed`.
--
-- A dependency names both milestones by the identifier of their rows, and
-- both foreign keys hold the project, so no row can name another project's
-- milestone. `milestone_dependents` reads them by the milestone depended on.
--
-- The migration only adds: an empty table, its index, and the two event
-- kinds in the events' check, whose old kinds all stay, so every row stored
-- before passes it. An image older than this migration refuses to start
-- against a database that ran it.

CREATE TABLE milestone_dependencies (
    project_id BIGINT NOT NULL,
    milestone_id BIGINT NOT NULL,
    depends_on_id BIGINT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    CONSTRAINT milestone_dependencies_pkey PRIMARY KEY (milestone_id, depends_on_id),
    CONSTRAINT milestone_dependencies_milestone FOREIGN KEY (project_id, milestone_id)
        REFERENCES milestones (project_id, id),
    CONSTRAINT milestone_dependencies_target FOREIGN KEY (project_id, depends_on_id)
        REFERENCES milestones (project_id, id),
    CONSTRAINT milestone_dependencies_created CHECK (created_at_ms >= 0),
    CONSTRAINT milestone_dependencies_not_itself CHECK (milestone_id <> depends_on_id)
);

CREATE INDEX milestone_dependents ON milestone_dependencies (depends_on_id, milestone_id);

ALTER TABLE events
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
            'task_edited'
        )
    );
