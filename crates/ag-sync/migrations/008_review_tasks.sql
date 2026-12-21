-- Review tasks, which Sync files when a lens is due and which end in a record
-- instead of landed work. A review keeps its lens, the point its delta counts
-- from, and its time box in columns that only a review sets. The task kinds
-- gain `review`. Each constraint is added unvalidated and then validated,
-- which checks the rows already there; no existing row changes. The event
-- kinds are those of migration 007, which already holds the review ones.

ALTER TABLE tasks ADD COLUMN review_lens TEXT;
ALTER TABLE tasks ADD COLUMN review_since_seq BIGINT;
ALTER TABLE tasks ADD COLUMN review_since_ms BIGINT;
ALTER TABLE tasks ADD COLUMN review_time_box_hours BIGINT;

ALTER TABLE tasks DROP CONSTRAINT tasks_kind;
ALTER TABLE tasks ADD CONSTRAINT tasks_kind CHECK (kind = ANY (ARRAY['task', 'bug', 'checkpoint', 'spike', 'review'])) NOT VALID;
ALTER TABLE tasks VALIDATE CONSTRAINT tasks_kind;

ALTER TABLE tasks ADD CONSTRAINT tasks_review_fields CHECK (
    (kind = 'review') = (review_lens IS NOT NULL)
    AND (review_lens IS NULL) = (review_since_seq IS NULL)
    AND (review_lens IS NULL) = (review_since_ms IS NULL)
    AND (review_lens IS NULL) = (review_time_box_hours IS NULL)
    AND (
        review_lens IS NULL
        OR (
            review_lens = ANY (ARRAY['board', 'security', 'structure', 'docs', 'design', 'delivery'])
            AND review_since_seq >= 0
            AND review_since_ms >= 0
            AND review_time_box_hours BETWEEN 1 AND 40
        )
    )
) NOT VALID;
ALTER TABLE tasks VALIDATE CONSTRAINT tasks_review_fields;
