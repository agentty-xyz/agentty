-- The lens, the point its delta counts from, and the time box of a review, a
-- task Sync files when a lens is due, as JSON. A task that is no review keeps
-- null. The migration only adds: no other row changes.

ALTER TABLE task ADD COLUMN review TEXT;
