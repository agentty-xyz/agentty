-- Milestones are ordered by `position`, and nothing reads or writes
-- `urgency` any more, as "Storage" in `docs/sync.md` describes. The owner
-- approved dropping the column and its check; the urgencies a milestone had
-- stay in the history of its `milestone_urgency_changed` events, which this
-- migration leaves alone.

SET LOCAL lock_timeout = '5s';

ALTER TABLE milestones
    DROP CONSTRAINT milestones_urgency_check,
    DROP COLUMN urgency;
