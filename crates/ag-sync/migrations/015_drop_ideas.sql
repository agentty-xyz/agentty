-- Deletes every idea, whatever its state, with its proposal, and every event of
-- an idea. Nothing reads them any more, and the deletion cannot be undone: only
-- a backup made before it holds them.
--
-- The milestones and tasks that an accepted idea created stay, and so does
-- every other event with its `seq`, so the log of a project that held ideas has
-- gaps. `projects.next_event_seq` does not change: no `seq` is used twice. The
-- constraints are added unvalidated and then validated, which checks the rows
-- that stay.

DELETE FROM events WHERE kind = ANY (ARRAY['idea_submitted', 'idea_proposed', 'idea_failed', 'idea_accepted', 'idea_rejected']);

ALTER TABLE events DROP CONSTRAINT events_kind_check;
ALTER TABLE events ADD CONSTRAINT events_kind_check CHECK (kind = ANY (ARRAY['task_created', 'task_claimed', 'claim_taken_over', 'note_added', 'claim_released', 'task_finished', 'task_canceled', 'milestone_created', 'milestone_edited', 'milestone_moved', 'milestone_urgency_changed', 'milestone_dependency_added', 'milestone_dependency_removed', 'milestone_done', 'milestone_canceled', 'milestone_reopened', 'task_milestone_set', 'task_milestone_cleared', 'task_dependency_added', 'task_dependency_removed', 'task_blocked', 'task_unblocked', 'task_link_added', 'task_link_removed', 'task_kind_changed', 'task_edited', 'task_repository_set', 'task_human_input_set', 'human_input_recorded', 'human_input_withdrawn', 'project_repository_added', 'project_repository_removed', 'decision_set', 'decision_revoked', 'time_box_passed', 'review_schedule_set', 'review_schedule_removed', 'review_recorded', 'decision_recorded', 'agents_decide_set', 'rule_set', 'rule_revoked'])) NOT VALID;
ALTER TABLE events VALIDATE CONSTRAINT events_kind_check;

ALTER TABLE events DROP CONSTRAINT events_names_something;
ALTER TABLE events ADD CONSTRAINT events_names_something CHECK (
    (task_number IS NULL AND milestone_id IS NULL)
    = (kind = ANY (ARRAY['project_repository_added', 'project_repository_removed', 'decision_set', 'decision_revoked', 'agents_decide_set', 'rule_set', 'rule_revoked']))
) NOT VALID;
ALTER TABLE events VALIDATE CONSTRAINT events_names_something;

DROP TABLE ideas;
