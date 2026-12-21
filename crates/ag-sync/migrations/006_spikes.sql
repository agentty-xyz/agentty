-- Spikes, tasks that test a hypothesis within a time box and end in a recorded
-- outcome instead of landed work. A spike keeps its hypothesis, signal, time
-- box, and exclusions in columns that only a spike sets, and the outcome of
-- its finish in a column that only a done spike sets. The task kinds gain
-- `spike` and the event kinds gain `time_box_passed`. Each constraint is added
-- unvalidated and then validated, which checks the rows already there; no
-- existing row changes.

ALTER TABLE tasks ADD COLUMN spike_hypothesis TEXT;
ALTER TABLE tasks ADD COLUMN spike_signal TEXT;
ALTER TABLE tasks ADD COLUMN spike_time_box_hours BIGINT;
ALTER TABLE tasks ADD COLUMN spike_out_of_scope TEXT[];
ALTER TABLE tasks ADD COLUMN spike_outcome TEXT;

ALTER TABLE tasks DROP CONSTRAINT tasks_kind;
ALTER TABLE tasks ADD CONSTRAINT tasks_kind CHECK (kind = ANY (ARRAY['task', 'bug', 'checkpoint', 'spike'])) NOT VALID;
ALTER TABLE tasks VALIDATE CONSTRAINT tasks_kind;

ALTER TABLE tasks ADD CONSTRAINT tasks_spike_fields CHECK (
    (kind = 'spike') = (spike_hypothesis IS NOT NULL)
    AND (spike_hypothesis IS NULL) = (spike_signal IS NULL)
    AND (spike_hypothesis IS NULL) = (spike_time_box_hours IS NULL)
    AND (spike_hypothesis IS NULL) = (spike_out_of_scope IS NULL)
    AND (
        spike_hypothesis IS NULL
        OR (
            char_length(spike_hypothesis) BETWEEN 1 AND 200
            AND char_length(spike_signal) BETWEEN 1 AND 200
            AND spike_time_box_hours BETWEEN 1 AND 40
            AND cardinality(spike_out_of_scope) <= 5
        )
    )
) NOT VALID;
ALTER TABLE tasks VALIDATE CONSTRAINT tasks_spike_fields;

ALTER TABLE tasks ADD CONSTRAINT tasks_spike_outcome CHECK (
    spike_outcome IS NULL
    OR (
        kind = 'spike'
        AND status = 'done'
        AND spike_outcome = ANY (ARRAY['confirmed', 'refuted', 'inconclusive'])
    )
) NOT VALID;
ALTER TABLE tasks VALIDATE CONSTRAINT tasks_spike_outcome;

ALTER TABLE events DROP CONSTRAINT events_kind_check;
ALTER TABLE events ADD CONSTRAINT events_kind_check CHECK (kind = ANY (ARRAY['task_created', 'task_claimed', 'claim_taken_over', 'note_added', 'claim_released', 'task_finished', 'task_canceled', 'milestone_created', 'milestone_edited', 'milestone_moved', 'milestone_urgency_changed', 'milestone_dependency_added', 'milestone_dependency_removed', 'milestone_done', 'milestone_canceled', 'milestone_reopened', 'task_milestone_set', 'task_milestone_cleared', 'task_dependency_added', 'task_dependency_removed', 'task_blocked', 'task_unblocked', 'task_link_added', 'task_link_removed', 'task_kind_changed', 'task_edited', 'task_repository_set', 'task_human_input_set', 'human_input_recorded', 'human_input_withdrawn', 'project_repository_added', 'project_repository_removed', 'decision_set', 'decision_revoked', 'idea_submitted', 'idea_proposed', 'idea_failed', 'idea_accepted', 'idea_rejected', 'time_box_passed'])) NOT VALID;
ALTER TABLE events VALIDATE CONSTRAINT events_kind_check;
