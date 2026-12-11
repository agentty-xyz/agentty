-- Every milestone has an urgency, `P0`, `P1`, or `P2`, that orders the work,
-- as "Milestones" in `docs/sync.md` describes. The milestones stored before
-- it existed become `P1`; every later one states its own, so the column
-- keeps no default. A change of urgency appends `milestone_urgency_changed`.

ALTER TABLE milestones
    ADD COLUMN urgency TEXT NOT NULL DEFAULT 'P1'
        CONSTRAINT milestones_urgency_check CHECK (urgency IN ('P0', 'P1', 'P2'));

ALTER TABLE milestones ALTER COLUMN urgency DROP DEFAULT;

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
