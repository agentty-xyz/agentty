-- The owner's two event kinds, as "Ideas" and "Storage" in `docs/sync.md`
-- describe: `idea_accepted` and `idea_rejected`, which, like the other events
-- of ideas, name neither a task nor a milestone.
--
-- The migration only admits the two kinds; no row changes. It waits at most
-- five seconds for the events table's lock, so a long transaction fails the
-- start, which the platform retries, instead of stalling every write behind
-- it. An image older than this migration cannot read an event of the new
-- kinds, which is why the platform deploys first.

SET LOCAL lock_timeout = '5s';

ALTER TABLE events
    DROP CONSTRAINT events_names_something,
    ADD CONSTRAINT events_names_something CHECK (
        (task_number IS NULL AND milestone_id IS NULL)
        = (kind IN (
            'project_repository_added',
            'project_repository_removed',
            'decision_set',
            'decision_revoked',
            'idea_submitted',
            'idea_proposed',
            'idea_failed',
            'idea_accepted',
            'idea_rejected'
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
            'idea_submitted',
            'idea_proposed',
            'idea_failed',
            'idea_accepted',
            'idea_rejected'
        )
    );
