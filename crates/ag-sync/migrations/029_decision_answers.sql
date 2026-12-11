-- The answer of a standing decision to a task's forecast, as "Standing
-- decisions" and "Storage" in `docs/sync.md` describe: a recorded input keeps
-- the topic of the decision that gave it, or none for a person's answer, and
-- revoking a decision withdraws its answers with a new event kind,
-- `human_input_withdrawn`, which names a task.
--
-- The migration adds, to `tasks`, one nullable column with no default and one
-- named check that reads every row once, and admits the new event kind. Every
-- stored answer stays a person's: no row is rewritten and no existing value
-- changes. It waits at most five seconds for each table's lock, so a long
-- transaction fails the start, which the platform retries, instead of
-- stalling every write behind it. An image older than this migration names
-- the columns it reads and writes, so it keeps working against the new
-- column, which it ignores, but it cannot read an event of the new kind,
-- which is why the platform deploys first.

SET LOCAL lock_timeout = '5s';

ALTER TABLE tasks
    ADD COLUMN human_input_decision TEXT,
    ADD CONSTRAINT tasks_human_input_decision CHECK (
        human_input_decision IS NULL OR (
            human_input_text IS NOT NULL
            AND human_input_decision IN ('merge', 'takeover', 'dependency_bump')
        )
    );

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
            'decision_revoked'
        )
    );
