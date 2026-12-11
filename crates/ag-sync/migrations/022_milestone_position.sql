-- Every milestone of a project has a dense, 1-based `position`, ordered
-- independently of its number, as "Milestones" and "Storage" in
-- `docs/sync.md` describe.
--
-- Existing milestones keep their urgency order (`P0`, `P1`, `P2`, then by
-- number) as their initial positions. `urgency` becomes nullable so new
-- milestones stop needing it once urgency is retired, while stored values
-- stay intact until a separate owner-approved migration drops the column.
-- `events` also admits `milestone_moved`, and `milestone_urgency_changed`
-- stays valid for historical events.

SET LOCAL lock_timeout = '5s';

ALTER TABLE milestones
    ADD COLUMN position BIGINT,
    ALTER COLUMN urgency DROP NOT NULL;

UPDATE milestones AS target
SET position = ranked.position
FROM (
    SELECT
        id,
        row_number() OVER (
            PARTITION BY project_id
            ORDER BY
                CASE urgency
                    WHEN 'P0' THEN 0
                    WHEN 'P1' THEN 1
                    ELSE 2
                END,
                number
        ) AS position
    FROM milestones
) AS ranked
WHERE target.id = ranked.id;

ALTER TABLE milestones
    ALTER COLUMN position SET NOT NULL,
    ADD CONSTRAINT milestones_position_positive CHECK (position >= 1),
    ADD CONSTRAINT milestones_project_position_key UNIQUE (project_id, position)
        DEFERRABLE INITIALLY DEFERRED;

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
            'project_repository_added',
            'project_repository_removed'
        )
    );
