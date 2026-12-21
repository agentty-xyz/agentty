-- The review schedule of each lens a project keeps: how often the lens is
-- reviewed, what the review reads, and the milestone that holds its tasks,
-- with who last set it and when. A project keeps one schedule per lens. The
-- event kinds gain `review_schedule_set`, `review_schedule_removed`, and
-- `review_recorded`; none joins the kinds that name no task and no milestone,
-- since the first two name the schedule's milestone and the last a task.
-- The constraint is added unvalidated and then validated, which checks the
-- rows already there; no existing row changes.

CREATE TABLE review_schedules (
    project_id BIGINT NOT NULL,
    lens TEXT COLLATE "C" NOT NULL,
    enabled BOOLEAN NOT NULL,
    every_days BIGINT NOT NULL,
    on_dependency_change BOOLEAN NOT NULL,
    time_box_hours BIGINT NOT NULL,
    scope TEXT NOT NULL,
    milestone_id BIGINT NOT NULL,
    next_due_at_ms BIGINT,
    updated_by TEXT NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    CONSTRAINT review_schedules_pkey PRIMARY KEY (project_id, lens),
    CONSTRAINT review_schedules_project FOREIGN KEY (project_id) REFERENCES projects (id),
    CONSTRAINT review_schedules_milestone FOREIGN KEY (project_id, milestone_id) REFERENCES milestones (project_id, id),
    CONSTRAINT review_schedules_lens CHECK (lens = ANY (ARRAY['board', 'security', 'structure', 'docs', 'design', 'delivery'])),
    CONSTRAINT review_schedules_every_days CHECK (every_days BETWEEN 1 AND 180),
    CONSTRAINT review_schedules_time_box CHECK (time_box_hours BETWEEN 1 AND 40),
    CONSTRAINT review_schedules_scope CHECK (char_length(scope) <= 1000),
    CONSTRAINT review_schedules_times CHECK (updated_at_ms >= 0 AND (next_due_at_ms IS NULL OR next_due_at_ms >= 0))
);

-- Serves the read of whether an enabled schedule names a milestone as its
-- home, which a milestone's closing makes.
CREATE INDEX review_schedules_home ON review_schedules (project_id, milestone_id) WHERE enabled;

ALTER TABLE events DROP CONSTRAINT events_kind_check;
ALTER TABLE events ADD CONSTRAINT events_kind_check CHECK (kind = ANY (ARRAY['task_created', 'task_claimed', 'claim_taken_over', 'note_added', 'claim_released', 'task_finished', 'task_canceled', 'milestone_created', 'milestone_edited', 'milestone_moved', 'milestone_urgency_changed', 'milestone_dependency_added', 'milestone_dependency_removed', 'milestone_done', 'milestone_canceled', 'milestone_reopened', 'task_milestone_set', 'task_milestone_cleared', 'task_dependency_added', 'task_dependency_removed', 'task_blocked', 'task_unblocked', 'task_link_added', 'task_link_removed', 'task_kind_changed', 'task_edited', 'task_repository_set', 'task_human_input_set', 'human_input_recorded', 'human_input_withdrawn', 'project_repository_added', 'project_repository_removed', 'decision_set', 'decision_revoked', 'idea_submitted', 'idea_proposed', 'idea_failed', 'idea_accepted', 'idea_rejected', 'time_box_passed', 'review_schedule_set', 'review_schedule_removed', 'review_recorded'])) NOT VALID;
ALTER TABLE events VALIDATE CONSTRAINT events_kind_check;
